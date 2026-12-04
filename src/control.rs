use crate::config::Config;
use crate::modem::{ConnectionState, Modem};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlRequest {
    Status,
    Hangup,
    Reconnect,
    SetProfile { profile: String },
    SetRates { download_bps: u64, upload_bps: u64 },
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    pub ok: bool,
    pub message: String,
    pub stats: Option<crate::modem::Stats>,
}

impl ControlResponse {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            stats: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
            stats: None,
        }
    }

    pub fn with_stats(mut self, stats: crate::modem::Stats) -> Self {
        self.stats = Some(stats);
        self
    }
}

pub struct ControlServer {
    path: PathBuf,
    handle: Option<thread::JoinHandle<()>>,
    running: Arc<Mutex<bool>>,
}

impl ControlServer {
    pub fn start(path: PathBuf, modem: Arc<Modem>, config: Arc<Config>) -> io::Result<Self> {
        if path.exists() {
            match UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!(
                            "a dialupfs instance is already listening on {}",
                            path.display()
                        ),
                    ));
                }
                Err(_) => {
                    std::fs::remove_file(&path)?;
                }
            }
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let running = Arc::new(Mutex::new(true));
        let thread_running = running.clone();
        let thread_path = path.clone();
        let handle = thread::spawn(move || {
            while *thread_running.lock().unwrap() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let modem = modem.clone();
                        let config = config.clone();
                        thread::spawn(move || {
                            if let Err(error) = handle_client(stream, modem, config) {
                                if error.kind() != io::ErrorKind::BrokenPipe
                                    && error.kind() != io::ErrorKind::ConnectionReset
                                {
                                    eprintln!("dialupfs control: {error}");
                                }
                            }
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
            let _ = std::fs::remove_file(&thread_path);
        });
        Ok(Self {
            path,
            handle: Some(handle),
            running,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stop(&mut self) {
        *self.running.lock().unwrap() = false;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_client(stream: UnixStream, modem: Arc<Modem>, config: Arc<Config>) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request: ControlRequest = match serde_json::from_str(line.trim()) {
        Ok(request) => request,
        Err(error) => {
            let response = ControlResponse::error(format!("invalid request: {error}"));
            write_response(&stream, &response)?;
            return Ok(());
        }
    };
    let response = match request {
        ControlRequest::Ping => ControlResponse::ok("pong"),
        ControlRequest::Status => status_response(&modem, &config),
        ControlRequest::Hangup => match modem.disconnect(None) {
            Ok(()) => ControlResponse::ok("carrier dropped").with_stats(modem.stats(
                Some(config.mountpoint.display().to_string()),
                Some(config.source.display().to_string()),
            )),
            Err(error) => ControlResponse::error(error.to_string()),
        },
        ControlRequest::Reconnect => match modem.begin_reconnect() {
            Ok(()) => ControlResponse::ok("reconnected").with_stats(modem.stats(
                Some(config.mountpoint.display().to_string()),
                Some(config.source.display().to_string()),
            )),
            Err(error) => ControlResponse::error(error),
        },
        ControlRequest::SetProfile { profile } => match profile.parse() {
            Ok(profile) => {
                modem.set_profile(profile);
                ControlResponse::ok(format!("profile set to {profile}")).with_stats(modem.stats(
                    Some(config.mountpoint.display().to_string()),
                    Some(config.source.display().to_string()),
                ))
            }
            Err(error) => ControlResponse::error(error),
        },
        ControlRequest::SetRates {
            download_bps,
            upload_bps,
        } => {
            let mut rates = modem.negotiated_rates();
            rates.download_bps = download_bps.max(1);
            rates.upload_bps = upload_bps.max(1);
            modem.scheduler().set_rates(rates);
            ControlResponse::ok("line rates updated").with_stats(modem.stats(
                Some(config.mountpoint.display().to_string()),
                Some(config.source.display().to_string()),
            ))
        }
    };
    write_response(&stream, &response)
}

fn status_response(modem: &Arc<Modem>, config: &Arc<Config>) -> ControlResponse {
    let mut stats = modem.stats(
        Some(config.mountpoint.display().to_string()),
        Some(config.source.display().to_string()),
    );
    stats.read_only = config.read_only;
    stats.strict = config.strict;
    ControlResponse::ok(format!("{}", stats.state)).with_stats(stats)
}

fn write_response(mut stream: &UnixStream, response: &ControlResponse) -> io::Result<()> {
    let json = serde_json::to_string(response)?;
    stream.write_all(json.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

pub fn request(path: &Path, request: &ControlRequest) -> io::Result<ControlResponse> {
    let mut stream = UnixStream::connect(path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot connect to dialupfs control socket {}: {error}",
                path.display()
            ),
        )
    })?;
    let json = serde_json::to_string(request)?;
    stream.write_all(json.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    serde_json::from_str(line.trim())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

pub fn state_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Disconnected => "DISCONNECTED",
        ConnectionState::Dialing => "DIALING",
        ConnectionState::Negotiating => "NEGOTIATING",
        ConnectionState::Connected => "CONNECTED",
        ConnectionState::HangingUp => "HANGING_UP",
        ConnectionState::Error => "ERROR",
        ConnectionState::Reconnecting => "RECONNECTING",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::modem::DropPolicy;
    use crate::profile::ModemProfile;
    use crate::scheduler::Overhead;

    #[test]
    fn control_socket_roundtrip_reports_status() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let clock = FakeClock::new();
        let modem = Modem::new(
            clock,
            ModemProfile::V92,
            Overhead::default(),
            DropPolicy::default(),
        );
        modem.connect().unwrap();
        let mut config = Config::new(dir.path().join("src"), dir.path().join("mnt"));
        config.strict = true;
        let config = Arc::new(config);
        let mut server = ControlServer::start(socket.clone(), modem, config).unwrap();
        let response = request(&socket, &ControlRequest::Status).unwrap();
        assert!(response.ok);
        let stats = response.stats.unwrap();
        assert_eq!(stats.state, ConnectionState::Connected);
        assert!(stats.strict);
        assert_eq!(stats.negotiated_download_bps, 56_000);
        let hangup = request(&socket, &ControlRequest::Hangup).unwrap();
        assert!(hangup.ok);
        assert_eq!(hangup.stats.unwrap().state, ConnectionState::Disconnected);
        server.stop();
        assert!(!socket.exists());
    }

    #[test]
    fn reconnect_over_control_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let clock = FakeClock::new();
        let modem = Modem::new(
            clock,
            ModemProfile::V34,
            Overhead::default(),
            DropPolicy::default(),
        );
        let config = Arc::new(Config::new(dir.path().join("src"), dir.path().join("mnt")));
        let mut server = ControlServer::start(socket.clone(), modem, config).unwrap();
        let response = request(&socket, &ControlRequest::Reconnect).unwrap();
        assert!(response.ok);
        assert_eq!(response.stats.unwrap().state, ConnectionState::Connected);
        server.stop();
    }

    #[test]
    fn bad_request_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("control.sock");
        let clock = FakeClock::new();
        let modem = Modem::new(
            clock,
            ModemProfile::V34,
            Overhead::default(),
            DropPolicy::default(),
        );
        let config = Arc::new(Config::new(dir.path().join("src"), dir.path().join("mnt")));
        let mut server = ControlServer::start(socket.clone(), modem, config).unwrap();
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.write_all(b"not json\n").unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: ControlResponse = serde_json::from_str(line.trim()).unwrap();
        assert!(!response.ok);
        server.stop();
    }
}
