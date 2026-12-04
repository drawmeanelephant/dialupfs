//! Real FUSE mount tests.
//!
//! These tests are compiled on macOS and Linux, but are skipped unless a usable
//! FUSE device or macFUSE installation is present. On a developer machine
//! without macFUSE they report `ignored`, which is the expected state.
//!
//! Run them explicitly with:
//!
//! ```sh
//! DIALUPFS_FUSE_TESTS=1 cargo test --test mount -- --ignored --test-threads=1
//! ```

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn fuse_available() -> bool {
    if std::env::var("DIALUPFS_FUSE_TESTS").ok().as_deref() != Some("1") {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if !Path::new("/dev/fuse").exists() {
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let macfuse = Path::new("/Library/Filesystems/macfuse.fs").exists();
        let osxfuse = Path::new("/Library/Filesystems/osxfuse.fs").exists();
        if !macfuse && !osxfuse {
            return false;
        }
    }
    true
}

struct Mounted {
    child: Child,
    mountpoint: std::path::PathBuf,
    source: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Mounted {
    fn start(extra: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let mountpoint = temp.path().join("mount");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&mountpoint).unwrap();
        std::fs::write(source.join("hello.txt"), b"hello from the backing store").unwrap();
        let binary = env!("CARGO_BIN_EXE_dialupfs");
        let mut command = Command::new(binary);
        command
            .arg("mount")
            .arg(&source)
            .arg(&mountpoint)
            .arg("--handshake")
            .arg("off")
            .arg("--control-socket")
            .arg(temp.path().join("control.sock"))
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().unwrap();
        let mounted = Self {
            child,
            mountpoint: mountpoint.clone(),
            source,
            _temp: temp,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if mountpoint.join("hello.txt").exists() {
                return mounted;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("mount did not become ready at {}", mountpoint.display());
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.mountpoint.join(name)
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(&self.mountpoint).status();
        let _ = Command::new("fusermount3")
            .arg("-u")
            .arg(&self.mountpoint)
            .status();
        let _ = Command::new("fusermount")
            .arg("-u")
            .arg(&self.mountpoint)
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore]
fn mounted_read_write_rename_and_unmount() {
    if !fuse_available() {
        return;
    }
    let mounted = Mounted::start(&["--modem", "v92"]);
    let mut contents = String::new();
    std::fs::File::open(mounted.path("hello.txt"))
        .unwrap()
        .read_to_string(&mut contents)
        .unwrap();
    assert_eq!(contents, "hello from the backing store");

    std::fs::write(mounted.path("new.txt"), b"new data").unwrap();
    assert_eq!(
        std::fs::read(mounted.source.join("new.txt")).unwrap(),
        b"new data"
    );

    std::fs::rename(mounted.path("new.txt"), mounted.path("renamed.txt")).unwrap();
    assert!(!mounted.source.join("new.txt").exists());
    assert_eq!(
        std::fs::read(mounted.source.join("renamed.txt")).unwrap(),
        b"new data"
    );

    std::fs::create_dir(mounted.path("dir")).unwrap();
    std::fs::write(mounted.path("dir/file"), b"nested").unwrap();
    let mut names: Vec<_> = std::fs::read_dir(mounted.path("dir"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, vec![std::ffi::OsString::from("file")]);

    std::fs::remove_file(mounted.path("renamed.txt")).unwrap();
    std::fs::remove_file(mounted.path("dir/file")).unwrap();
    std::fs::remove_dir(mounted.path("dir")).unwrap();
}

#[test]
#[ignore]
fn read_only_mount_denies_writes() {
    if !fuse_available() {
        return;
    }
    let mounted = Mounted::start(&["--read-only"]);
    assert!(std::fs::write(mounted.path("new.txt"), b"nope").is_err());
    assert!(!mounted.source.join("new.txt").exists());
}

#[test]
#[ignore]
fn throttled_write_takes_at_least_the_line_time() {
    if !fuse_available() {
        return;
    }
    let mounted = Mounted::start(&["--modem", "v34", "--strict"]);
    let data = vec![0x5Au8; 4096];
    let start = Instant::now();
    let mut file = std::fs::File::create(mounted.path("slow.bin")).unwrap();
    file.write_all(&data).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let elapsed = start.elapsed();
    let expected = Duration::from_secs_f64(data.len() as f64 * 8.0 / 33_600.0);
    assert!(
        elapsed >= expected,
        "write took {elapsed:?}, expected at least {expected:?}"
    );
    let mut roundtrip = Vec::new();
    std::fs::File::open(mounted.path("slow.bin"))
        .unwrap()
        .read_to_end(&mut roundtrip)
        .unwrap();
    assert_eq!(roundtrip, data);
}

#[test]
#[ignore]
fn control_socket_reports_mounted_status() {
    if !fuse_available() {
        return;
    }
    let mounted = Mounted::start(&[]);
    let socket = mounted.mountpoint.parent().unwrap().join("control.sock");
    let response =
        dialupfs::control::request(&socket, &dialupfs::control::ControlRequest::Status).unwrap();
    assert!(response.ok);
    let stats = response.stats.unwrap();
    assert_eq!(stats.state, dialupfs::modem::ConnectionState::Connected);
    assert_eq!(stats.profile, "v90");
}
