use crate::audio::{AudioPlayer, Cue};
use crate::clock::SystemClock;
use crate::config::Config;
use crate::control::ControlServer;
use crate::fs::fuse;
use crate::link::Link;
use crate::modem::{ConnectionState, Modem};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct MountedVolume {
    pub config: Arc<Config>,
    pub modem: Arc<Modem>,
    pub link: Arc<Link>,
    pub control: Option<ControlServer>,
    audio: Option<AudioPlayer>,
}

impl MountedVolume {
    pub fn prepare(config: Config) -> io::Result<Self> {
        validate_mount_paths(&config.source, &config.mountpoint)?;
        let clock = Arc::new(SystemClock::default());
        let modem = Modem::new(
            clock.clone(),
            config.profile,
            config.overhead,
            config.drop_policy,
        );
        modem.scheduler().set_rates(config.rates());
        let link = Arc::new(Link::new(
            clock,
            modem.clone(),
            config.base_latency(),
            config.jitter(),
            config.drop_policy.seed,
        ));
        let audio = AudioPlayer::new(
            config.sound.enabled,
            config.sound.volume,
            config.drop_policy.seed,
        );
        Ok(Self {
            config: Arc::new(config),
            modem,
            link,
            control: None,
            audio: Some(audio),
        })
    }

    pub fn connect(&self) -> io::Result<ConnectionState> {
        if !self.config.connect_on_mount {
            return Ok(ConnectionState::Disconnected);
        }
        if let Some(audio) = &self.audio {
            let _ = audio.play_handshake(self.config.profile, "5550199", true);
        }
        let handshake = self.config.handshake.connect_delay();
        if !handshake.is_zero() {
            std::thread::sleep(handshake);
        }
        match self.modem.connect() {
            Ok(_) => Ok(ConnectionState::Connected),
            Err(message) => {
                if let Some(audio) = &self.audio {
                    let _ = audio.play_cue(Cue::Busy, self.config.profile);
                }
                Err(io::Error::new(io::ErrorKind::ConnectionRefused, message))
            }
        }
    }

    pub fn start_control(&mut self) -> io::Result<()> {
        let server = ControlServer::start(
            self.config.control_socket.clone(),
            self.modem.clone(),
            self.config.clone(),
        )?;
        self.control = Some(server);
        Ok(())
    }

    pub fn run(mut self) -> io::Result<()> {
        self.connect()?;
        self.start_control()?;
        let running = Arc::new(AtomicBool::new(true));
        install_signal_handler(running.clone())?;
        let config = self.config.clone();
        let modem = self.modem.clone();
        let link = self.link.clone();
        let session = match fuse::spawn(config.clone(), modem.clone(), link) {
            Ok(session) => session,
            Err(error) => {
                let _ = modem.disconnect(None);
                if let Some(audio) = &self.audio {
                    audio.cleanup();
                }
                if let Some(mut control) = self.control.take() {
                    control.stop();
                }
                return Err(error);
            }
        };
        println!(
            "dialupfs: {} mounted at {} ({} down / {} up)",
            config.profile,
            config.mountpoint.display(),
            crate::scheduler::human_rate(config.rates().download_bps),
            crate::scheduler::human_rate(config.rates().upload_bps)
        );
        println!(
            "dialupfs: control socket {}, press Ctrl-C to hang up",
            config.control_socket.display()
        );
        while running.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            if modem.state() == ConnectionState::Error {
                eprintln!("dialupfs: connection error; waiting for reconnect command");
                while modem.state() == ConnectionState::Error && running.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        drop(session);
        let _ = modem.disconnect(None);
        if let Some(audio) = &self.audio {
            let _ = audio.play_cue(Cue::Disconnect, self.config.profile);
            audio.cleanup();
        }
        if let Some(mut control) = self.control.take() {
            control.stop();
        }
        println!("dialupfs: unmounted {}", config.mountpoint.display());
        Ok(())
    }
}

pub fn validate_mount_paths(source: &Path, mountpoint: &Path) -> io::Result<()> {
    let source = source.canonicalize().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot access source {}: {error}", source.display()),
        )
    })?;
    if !source.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("source {} is not a directory", source.display()),
        ));
    }
    if !mountpoint.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("mountpoint {} does not exist", mountpoint.display()),
        ));
    }
    if !mountpoint.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("mountpoint {} is not a directory", mountpoint.display()),
        ));
    }
    let mountpoint = mountpoint.canonicalize()?;
    if source == mountpoint {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and mountpoint must differ",
        ));
    }
    if mountpoint.starts_with(&source) || source.starts_with(&mountpoint) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "mountpoint {} and source {} overlap; recursive mounts are not allowed",
                mountpoint.display(),
                source.display()
            ),
        ));
    }
    if crate::fs::is_mountpoint(&source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "source {} is itself a mount point; recursive mounts are not allowed",
                source.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn install_signal_handler(running: Arc<AtomicBool>) -> io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) < 0
            || libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    RUNNING.store(true, Ordering::SeqCst);
    let flag = running;
    std::thread::spawn(move || {
        while RUNNING.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(false, Ordering::SeqCst);
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_signal_handler(running: Arc<AtomicBool>) -> io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) < 0
            || libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    RUNNING.store(true, Ordering::SeqCst);
    let flag = running;
    std::thread::spawn(move || {
        while RUNNING.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        flag.store(false, Ordering::SeqCst);
    });
    Ok(())
}

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn handle_signal(_: libc::c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

pub fn unmount(mountpoint: &Path) -> io::Result<()> {
    let mountpoint = mountpoint
        .canonicalize()
        .unwrap_or_else(|_| mountpoint.to_path_buf());
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("umount")
            .arg(&mountpoint)
            .status()?;
        if status.success() {
            return Ok(());
        }
        let status = std::process::Command::new("diskutil")
            .arg("unmount")
            .arg("force")
            .arg(&mountpoint)
            .status()?;
        if status.success() {
            return Ok(());
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::process::Command::new("fusermount3")
            .arg("-u")
            .arg(&mountpoint)
            .status()
        {
            if status.success() {
                return Ok(());
            }
        }
        if let Ok(status) = std::process::Command::new("fusermount")
            .arg("-u")
            .arg(&mountpoint)
            .status()
        {
            if status.success() {
                return Ok(());
            }
        }
    }
    Err(io::Error::other(format!(
        "failed to unmount {}",
        mountpoint.display()
    )))
}

pub fn default_dial_string(seed: u64) -> String {
    let number = 1_000_000 + (seed % 9_000_000);
    format!("555{number:07}")
}

pub fn is_mountpoint(path: &Path) -> bool {
    crate::fs::is_mountpoint(path)
}

pub fn socket_path_for(mountpoint: &Path) -> PathBuf {
    crate::config::socket_for_mount(mountpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_recursive_mount_layout() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let nested = source.join("mnt");
        std::fs::create_dir(&nested).unwrap();
        assert!(validate_mount_paths(&source, &nested).is_err());
        assert!(validate_mount_paths(&source, &source).is_err());
    }

    #[test]
    fn accepts_sibling_mountpoint() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let mount = dir.path().join("mount");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&mount).unwrap();
        assert!(validate_mount_paths(&source, &mount).is_ok());
    }

    #[test]
    fn dial_string_is_stable() {
        assert_eq!(default_dial_string(42), default_dial_string(42));
        assert_ne!(default_dial_string(1), default_dial_string(2));
    }
}
