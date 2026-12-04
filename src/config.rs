use crate::modem::DropPolicy;
use crate::profile::ModemProfile;
use crate::scheduler::Overhead;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandshakeMode {
    Off,
    Fast,
    Full,
}

impl HandshakeMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Ok(HandshakeMode::Off),
            "fast" | "short" => Ok(HandshakeMode::Fast),
            "full" | "on" | "true" => Ok(HandshakeMode::Full),
            _ => Err(format!(
                "unknown handshake mode `{value}` (off, fast, full)"
            )),
        }
    }

    pub fn connect_delay(self) -> Duration {
        match self {
            HandshakeMode::Off => Duration::ZERO,
            HandshakeMode::Fast => Duration::from_millis(350),
            HandshakeMode::Full => Duration::from_millis(2_400),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoundConfig {
    pub enabled: bool,
    pub volume: f32,
    pub device: Option<String>,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            volume: 0.6,
            device: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub source: PathBuf,
    pub mountpoint: PathBuf,
    pub profile: ModemProfile,
    pub download_bps: Option<u64>,
    pub upload_bps: Option<u64>,
    pub latency_ms: u64,
    pub jitter_ms: u64,
    pub handshake: HandshakeMode,
    pub sound: SoundConfig,
    pub strict: bool,
    pub drop_policy: DropPolicy,
    pub read_only: bool,
    pub overhead: Overhead,
    pub control_socket: PathBuf,
    pub connect_on_mount: bool,
}

impl Config {
    pub fn new(source: PathBuf, mountpoint: PathBuf) -> Self {
        let control_socket = default_control_socket();
        Self {
            source,
            mountpoint,
            profile: ModemProfile::default(),
            download_bps: None,
            upload_bps: None,
            latency_ms: 0,
            jitter_ms: 0,
            handshake: HandshakeMode::Fast,
            sound: SoundConfig::default(),
            strict: false,
            drop_policy: DropPolicy::default(),
            read_only: false,
            overhead: Overhead::default(),
            control_socket,
            connect_on_mount: true,
        }
    }

    pub fn rates(&self) -> crate::profile::LineRates {
        let nominal = self.profile.rates();
        crate::profile::LineRates {
            download_bps: self.download_bps.unwrap_or(nominal.download_bps).max(1),
            upload_bps: self.upload_bps.unwrap_or(nominal.upload_bps).max(1),
        }
    }

    pub fn base_latency(&self) -> Duration {
        Duration::from_millis(self.latency_ms)
    }

    pub fn jitter(&self) -> Duration {
        Duration::from_millis(self.jitter_ms)
    }
}

fn default_control_socket() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("dialupfs.sock");
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    std::env::temp_dir().join(format!("dialupfs-{user}.sock"))
}

pub fn socket_for_mount(mountpoint: &std::path::Path) -> PathBuf {
    let mut hasher = Fnv1a::new();
    hasher.write(mountpoint.to_string_lossy().as_bytes());
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("dialupfs-{:016x}.sock", hasher.finish()))
}

struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= *byte as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_are_independent() {
        let mut config = Config::new(PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b"));
        config.profile = ModemProfile::V92;
        config.upload_bps = Some(12_345);
        let rates = config.rates();
        assert_eq!(rates.download_bps, 56_000);
        assert_eq!(rates.upload_bps, 12_345);
    }

    #[test]
    fn zero_rate_override_is_rejected() {
        let mut config = Config::new(PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b"));
        config.download_bps = Some(0);
        assert_eq!(config.rates().download_bps, 1);
    }

    #[test]
    fn mount_socket_paths_are_stable_and_distinct() {
        let a = socket_for_mount(std::path::Path::new("/tmp/a"));
        let b = socket_for_mount(std::path::Path::new("/tmp/b"));
        assert_eq!(a, socket_for_mount(std::path::Path::new("/tmp/a")));
        assert_ne!(a, b);
        assert!(a.to_string_lossy().ends_with(".sock"));
    }

    #[test]
    fn handshake_parsing() {
        assert_eq!(HandshakeMode::parse("off").unwrap(), HandshakeMode::Off);
        assert_eq!(HandshakeMode::parse("FULL").unwrap(), HandshakeMode::Full);
        assert!(HandshakeMode::parse("loud").is_err());
    }
}
