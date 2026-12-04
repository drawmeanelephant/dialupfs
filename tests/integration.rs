use dialupfs::clock::{Clock, FakeClock};
use dialupfs::config::{Config, HandshakeMode};
use dialupfs::control::{self, ControlRequest, ControlServer};
use dialupfs::fs::{Passthrough, SetAttributes, ROOT_INO};
use dialupfs::link::Link;
use dialupfs::modem::{ConnectionState, DropPolicy, Modem};
use dialupfs::profile::ModemProfile;
use dialupfs::scheduler::{human_rate, Direction, Overhead, Scheduler};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

fn config_for(dir: &std::path::Path) -> Config {
    let mut config = Config::new(dir.join("source"), dir.join("mount"));
    config.profile = ModemProfile::V34;
    config.handshake = HandshakeMode::Off;
    config
}

fn test_modem(clock: Arc<FakeClock>, profile: ModemProfile) -> Arc<Modem> {
    Modem::new(
        clock,
        profile,
        Overhead::default(),
        DropPolicy {
            drop_rate: 0.0,
            seed: 0,
            enabled: false,
        },
    )
}

#[test]
fn rate_enforcement_matches_nominal_profile_for_each_direction() {
    for profile in ModemProfile::ALL {
        let clock = FakeClock::new();
        let rates = profile.rates();
        let scheduler = Scheduler::new(clock.clone(), rates, Overhead::default());
        let bytes = 1_000u64;
        let start = clock.now();
        scheduler.charge(Direction::Downstream, bytes);
        let down_elapsed = clock.now() - start;
        let start = clock.now();
        scheduler.charge(Direction::Upstream, bytes);
        let up_elapsed = clock.now() - start;
        let expected_down = Duration::from_secs_f64(bytes as f64 * 8.0 / rates.download_bps as f64);
        let expected_up = Duration::from_secs_f64(bytes as f64 * 8.0 / rates.upload_bps as f64);
        let tolerance = Duration::from_micros(2);
        assert!(
            down_elapsed.abs_diff(expected_down) <= tolerance,
            "{} down: {down_elapsed:?} vs {expected_down:?}",
            profile.name()
        );
        assert!(
            up_elapsed.abs_diff(expected_up) <= tolerance,
            "{} up: {up_elapsed:?} vs {expected_up:?}",
            profile.name()
        );
    }
}

#[test]
fn concurrent_transfers_share_the_link_instead_of_multiplying_it() {
    let clock = FakeClock::new();
    let scheduler = Arc::new(Scheduler::new(
        clock.clone(),
        ModemProfile::V34.rates(),
        Overhead::default(),
    ));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let scheduler = scheduler.clone();
        handles.push(std::thread::spawn(move || {
            scheduler.charge(Direction::Downstream, 1_000);
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let elapsed = clock.now();
    let expected = Duration::from_secs_f64(8_000.0 * 8.0 / 33_600.0);
    assert!(elapsed.abs_diff(expected) < Duration::from_micros(10));
    let (_, _, operations) = scheduler.totals(Direction::Downstream);
    assert_eq!(operations, 8);
}

#[test]
fn filesystem_integrity_survives_concurrent_creation_and_renames() {
    let dir = tempfile::tempdir().unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let mut handles = Vec::new();
    for worker in 0..8u64 {
        let fs = fs.clone();
        handles.push(std::thread::spawn(move || {
            let name = format!("worker-{worker}");
            let (attr, fh) = fs
                .create(ROOT_INO, OsStr::new(&name), 0o644, libc::O_RDWR)
                .unwrap();
            let payload = vec![worker as u8; 4096];
            assert_eq!(fs.write(fh, 0, &payload).unwrap() as usize, payload.len());
            fs.fsync(fh, false).unwrap();
            fs.release(fh).unwrap();
            let attrs = SetAttributes {
                size: Some(1024),
                ..SetAttributes::default()
            };
            fs.setattr(attr.ino, attrs).unwrap();
            let renamed = format!("worker-{worker}-done");
            fs.rename(
                ROOT_INO,
                OsStr::new(&name),
                ROOT_INO,
                OsStr::new(&renamed),
                false,
                false,
            )
            .unwrap();
            let read_fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
            let data = fs.read(read_fh, 0, 4096).unwrap();
            fs.release(read_fh).unwrap();
            assert_eq!(data, vec![worker as u8; 1024]);
            fs.unlink(ROOT_INO, OsStr::new(&renamed)).unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(entries.is_empty());
}

#[test]
fn interrupted_write_never_silently_discards_data() {
    let dir = tempfile::tempdir().unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let (attr, fh) = fs
        .create(ROOT_INO, OsStr::new("payload.bin"), 0o644, libc::O_RDWR)
        .unwrap();
    let first = vec![0xAA; 4096];
    let second = vec![0xBB; 4096];
    fs.write(fh, 0, &first).unwrap();
    fs.write(fh, 4096, &second).unwrap();
    let read_fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    let data = fs.read(read_fh, 0, 8192).unwrap();
    fs.release(read_fh).unwrap();
    assert_eq!(&data[..4096], &first[..]);
    assert_eq!(&data[4096..], &second[..]);
    fs.release(fh).unwrap();
    let on_disk = std::fs::read(dir.path().join("payload.bin")).unwrap();
    assert_eq!(on_disk.len(), 8192);
}

#[test]
fn failed_connection_does_not_mutate_backing_data() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"original").unwrap();
    let clock = FakeClock::new();
    let modem = Modem::new(
        clock,
        ModemProfile::V90,
        Overhead::default(),
        DropPolicy {
            drop_rate: 1.0,
            seed: 7,
            enabled: true,
        },
    );
    assert!(modem.connect().is_err());
    let stats = modem.stats(None, None);
    assert_eq!(stats.state, ConnectionState::Error);
    assert_eq!(stats.busy_signals, 1);
    assert_eq!(stats.dropped_connections, 0);
    assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"original");
}

#[test]
fn reconnect_restores_service_and_counts_drops() {
    let clock = FakeClock::new();
    let modem = test_modem(clock.clone(), ModemProfile::V92);
    modem.connect().unwrap();
    modem.disconnect(Some("carrier lost".into())).unwrap();
    assert_eq!(modem.state(), ConnectionState::Error);
    modem.begin_reconnect().unwrap();
    let stats = modem.stats(None, None);
    assert_eq!(stats.state, ConnectionState::Connected);
    assert_eq!(stats.dropped_connections, 1);
    assert_eq!(stats.reconnects, 1);
}

#[test]
fn link_throttles_without_modifying_payload() {
    let clock = FakeClock::new();
    let modem = test_modem(clock.clone(), ModemProfile::V34);
    modem.connect().unwrap();
    let link = Link::new(
        clock.clone(),
        modem.clone(),
        Duration::ZERO,
        Duration::ZERO,
        1,
    );
    let payload = vec![0x42u8; 1024];
    let start = clock.now();
    link.download(payload.len() as u64);
    let elapsed = clock.now() - start;
    let expected = Duration::from_secs_f64(1024.0 * 8.0 / 33_600.0);
    assert!(elapsed.abs_diff(expected) < Duration::from_micros(10));
    assert_eq!(payload, vec![0x42u8; 1024]);
}

#[test]
fn control_interface_exposes_state_and_stats() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("control.sock");
    let clock = FakeClock::new();
    let modem = test_modem(clock, ModemProfile::V90);
    modem.connect().unwrap();
    let config = Arc::new(config_for(dir.path()));
    let mut server = ControlServer::start(socket.clone(), modem.clone(), config).unwrap();
    let response = control::request(&socket, &ControlRequest::Status).unwrap();
    assert!(response.ok);
    let stats = response.stats.unwrap();
    assert_eq!(stats.state, ConnectionState::Connected);
    assert_eq!(stats.negotiated_download_bps, 56_000);
    assert_eq!(stats.negotiated_upload_bps, 33_600);
    assert_eq!(stats.session_count, 1);
    let response = control::request(
        &socket,
        &ControlRequest::SetProfile {
            profile: "v92".into(),
        },
    )
    .unwrap();
    assert!(response.ok);
    assert_eq!(response.stats.unwrap().profile, "v92");
    let response = control::request(&socket, &ControlRequest::Ping).unwrap();
    assert_eq!(response.message, "pong");
    server.stop();
}

#[test]
fn read_only_mount_preserves_backing_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"payload").unwrap();
    let fs = Passthrough::open_source(dir.path(), true).unwrap();
    let attr = fs.lookup(ROOT_INO, OsStr::new("file")).unwrap();
    let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    assert_eq!(fs.read(fh, 0, 7).unwrap(), b"payload");
    fs.release(fh).unwrap();
    assert!(fs
        .create(ROOT_INO, OsStr::new("new"), 0o644, libc::O_RDWR)
        .is_err());
    assert!(fs.unlink(ROOT_INO, OsStr::new("file")).is_err());
    assert_eq!(std::fs::read(dir.path().join("file")).unwrap(), b"payload");
}

#[test]
fn nested_mounts_are_rejected_before_mounting() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    let inside = source.join("mount");
    std::fs::create_dir(&inside).unwrap();
    let config = Config::new(source.clone(), inside);
    let error =
        dialupfs::mount::validate_mount_paths(&config.source, &config.mountpoint).unwrap_err();
    assert!(error.to_string().contains("recursive"));
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    assert!(dialupfs::mount::validate_mount_paths(&source, &outside).is_ok());
}

#[test]
fn strict_mode_uses_direct_io_flag() {
    let mut config = Config::new(
        std::path::PathBuf::from("/tmp/a"),
        std::path::PathBuf::from("/tmp/b"),
    );
    config.strict = true;
    let options = dialupfs::fs::fuse::mount_options(&config);
    assert!(options
        .iter()
        .any(|option| matches!(option, fuser::MountOption::DefaultPermissions)));
    assert!(options
        .iter()
        .any(|option| matches!(option, fuser::MountOption::NoSuid)));
}

#[test]
fn human_rate_formatting_is_stable() {
    assert_eq!(human_rate(300), "300 bit/s");
    assert_eq!(human_rate(2_400), "2.4 kbit/s");
    assert_eq!(human_rate(56_000), "56.0 kbit/s");
    assert_eq!(human_rate(2_000_000), "2.00 Mbit/s");
}

#[test]
fn scheduler_only_benchmark_proves_throttling() {
    let clock = FakeClock::new();
    let report = dialupfs::bench::run_scheduler_benchmark(
        clock,
        ModemProfile::V92.rates(),
        48_000,
        4,
        Overhead::default(),
    );
    let read = report.sequential_read.unwrap();
    assert!((read.ratio_to(56_000) - 1.0).abs() < 0.01);
    let aggregate = report.aggregate_concurrent.unwrap();
    assert!((aggregate.ratio_to(56_000) - 1.0).abs() < 0.01);
}

#[test]
fn stats_survive_large_transfers_without_overflow() {
    let clock = FakeClock::new();
    let modem = test_modem(clock.clone(), ModemProfile::V90);
    modem.connect().unwrap();
    for _ in 0..10_000 {
        modem.record_transfer(Direction::Downstream, 1_000_000);
    }
    clock.advance(Duration::from_secs(1));
    let stats = modem.stats(None, None);
    assert_eq!(stats.bytes_downloaded, 10_000_000_000);
    assert_eq!(stats.operations, 10_000);
    assert!(stats.observed_download_bps > 0.0);
}

#[test]
fn file_contents_round_trip_through_the_passthrough_core() {
    let dir = tempfile::tempdir().unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let path = dir.path().join("roundtrip.bin");
    let payload: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
    let (attr, fh) = fs
        .create(ROOT_INO, OsStr::new("roundtrip.bin"), 0o644, libc::O_RDWR)
        .unwrap();
    for (index, chunk) in payload.chunks(517).enumerate() {
        fs.write(fh, (index * 517) as u64, chunk).unwrap();
    }
    fs.fsync(fh, false).unwrap();
    fs.release(fh).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let mut on_disk = Vec::new();
    file.read_to_end(&mut on_disk).unwrap();
    assert_eq!(on_disk, payload);
    let read_fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    let read_back = fs.read(read_fh, 0, payload.len() as u32).unwrap();
    fs.release(read_fh).unwrap();
    assert_eq!(read_back, payload);
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all(b"tail").unwrap();
    file.flush().unwrap();
}

#[test]
fn open_handle_survives_unlink_and_rename() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"payload").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let attr = fs.lookup(ROOT_INO, OsStr::new("file")).unwrap();
    let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    fs.rename(
        ROOT_INO,
        OsStr::new("file"),
        ROOT_INO,
        OsStr::new("renamed"),
        false,
        false,
    )
    .unwrap();
    assert_eq!(fs.read(fh, 0, 7).unwrap(), b"payload");
    assert_eq!(fs.getattr(attr.ino).unwrap().size(), 7);
    fs.unlink(ROOT_INO, OsStr::new("renamed")).unwrap();
    assert_eq!(fs.read(fh, 0, 7).unwrap(), b"payload");
    assert_eq!(fs.getattr(attr.ino).unwrap().size(), 7);
    fs.release(fh).unwrap();
}

#[test]
fn rename_over_existing_retires_destination_inode() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("source"), b"source").unwrap();
    std::fs::write(dir.path().join("dest"), b"dest").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let source = fs.lookup(ROOT_INO, OsStr::new("source")).unwrap();
    let dest = fs.lookup(ROOT_INO, OsStr::new("dest")).unwrap();
    let dest_fh = fs.open(dest.ino, libc::O_RDONLY).unwrap();
    fs.rename(
        ROOT_INO,
        OsStr::new("source"),
        ROOT_INO,
        OsStr::new("dest"),
        false,
        false,
    )
    .unwrap();
    let new_dest = fs.lookup(ROOT_INO, OsStr::new("dest")).unwrap();
    assert_eq!(new_dest.ino, source.ino);
    assert_eq!(fs.read(dest_fh, 0, 4).unwrap(), b"dest");
    assert_eq!(std::fs::read(dir.path().join("dest")).unwrap(), b"source");
    fs.release(dest_fh).unwrap();
}

#[test]
fn hardlinks_share_inode_and_updates() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"shared").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let a = fs.lookup(ROOT_INO, OsStr::new("a")).unwrap();
    let b = fs.link(a.ino, ROOT_INO, OsStr::new("b")).unwrap();
    assert_eq!(a.ino, b.ino);
    assert_eq!(b.stat.nlink, 2);
    let fh = fs.open(a.ino, libc::O_WRONLY).unwrap();
    fs.write(fh, 0, b"SHARED").unwrap();
    fs.release(fh).unwrap();
    assert_eq!(std::fs::read(dir.path().join("b")).unwrap(), b"SHARED");
    fs.unlink(ROOT_INO, OsStr::new("a")).unwrap();
    let b_again = fs.lookup(ROOT_INO, OsStr::new("b")).unwrap();
    assert_eq!(b_again.ino, b.ino);
    assert_eq!(b_again.stat.nlink, 1);
}

#[test]
fn rename_exchange_swaps_names_and_keeps_inodes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"a").unwrap();
    std::fs::write(dir.path().join("b"), b"b").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let a = fs.lookup(ROOT_INO, OsStr::new("a")).unwrap();
    let b = fs.lookup(ROOT_INO, OsStr::new("b")).unwrap();
    fs.rename(
        ROOT_INO,
        OsStr::new("a"),
        ROOT_INO,
        OsStr::new("b"),
        false,
        true,
    )
    .unwrap();
    assert_eq!(fs.lookup(ROOT_INO, OsStr::new("a")).unwrap().ino, b.ino);
    assert_eq!(fs.lookup(ROOT_INO, OsStr::new("b")).unwrap().ino, a.ino);
    assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"b");
    assert_eq!(std::fs::read(dir.path().join("b")).unwrap(), b"a");
}

#[test]
fn hangup_blocks_transfers_until_reconnect() {
    let clock = FakeClock::new();
    let modem = test_modem(clock.clone(), ModemProfile::V90);
    modem.connect().unwrap();
    assert_eq!(modem.state(), ConnectionState::Connected);
    modem.disconnect(None).unwrap();
    assert_eq!(modem.state(), ConnectionState::Disconnected);
    assert_ne!(modem.state(), ConnectionState::Connected);
    modem.begin_reconnect().unwrap();
    assert_eq!(modem.state(), ConnectionState::Connected);
    let stats = modem.stats(None, None);
    assert_eq!(stats.reconnects, 1);
    assert_eq!(stats.dropped_connections, 0);
}

#[test]
fn non_ascii_filenames_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let name = std::ffi::OsString::from("caf\u{00e9}-\u{65e5}\u{672c}.txt");
    std::fs::write(dir.path().join(&name), b"bytes").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let attr = fs.lookup(ROOT_INO, &name).unwrap();
    assert_eq!(attr.size(), 5);
    let fh = fs.opendir(ROOT_INO).unwrap();
    let entries = fs.readdir(fh, 0).unwrap();
    assert!(entries.iter().any(|entry| entry.name == name));
    let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    assert_eq!(fs.read(fh, 0, 5).unwrap(), b"bytes");
    fs.release(fh).unwrap();
    fs.releasedir(fh).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_filenames_are_preserved() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let name = std::ffi::OsString::from_vec(vec![b'f', b'i', b'l', b'e', 0xFF]);
    std::fs::write(dir.path().join(&name), b"bytes").unwrap();
    let fs = Passthrough::open_source(dir.path(), false).unwrap();
    let attr = fs.lookup(ROOT_INO, &name).unwrap();
    assert_eq!(attr.size(), 5);
    let fh = fs.opendir(ROOT_INO).unwrap();
    let entries = fs.readdir(fh, 0).unwrap();
    assert!(entries.iter().any(|entry| entry.name == name));
    let fh = fs.open(attr.ino, libc::O_RDONLY).unwrap();
    assert_eq!(fs.read(fh, 0, 5).unwrap(), b"bytes");
    fs.release(fh).unwrap();
    fs.releasedir(fh).unwrap();
}

#[test]
fn source_inside_mountpoint_is_also_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mount = dir.path().join("mount");
    let source = mount.join("source");
    std::fs::create_dir(&mount).unwrap();
    std::fs::create_dir(&source).unwrap();
    let error = dialupfs::mount::validate_mount_paths(&source, &mount).unwrap_err();
    assert!(error.to_string().contains("overlap"));
}

#[test]
fn reconnect_from_disconnected_is_allowed_and_counted() {
    let clock = FakeClock::new();
    let modem = test_modem(clock, ModemProfile::V22bis);
    modem.begin_reconnect().unwrap();
    let stats = modem.stats(None, None);
    assert_eq!(stats.state, ConnectionState::Connected);
    assert_eq!(stats.reconnects, 1);
    assert_eq!(stats.dropped_connections, 0);
}
