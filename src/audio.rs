use crate::profile::ModemProfile;
use std::f32::consts::PI;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub const SAMPLE_RATE: u32 = 44_100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    Dial,
    Ringback,
    Negotiate,
    Connected,
    Busy,
    Disconnect,
}

impl Cue {
    pub fn name(self) -> &'static str {
        match self {
            Cue::Dial => "dial",
            Cue::Ringback => "ringback",
            Cue::Negotiate => "negotiate",
            Cue::Connected => "connected",
            Cue::Busy => "busy",
            Cue::Disconnect => "disconnect",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pcm {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
}

impl Pcm {
    pub fn new(samples: Vec<i16>) -> Self {
        Self {
            samples,
            sample_rate: SAMPLE_RATE,
        }
    }

    pub fn duration(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.samples.len() as f64 / self.sample_rate as f64)
    }

    pub fn append(&mut self, other: &Pcm) {
        self.samples.extend_from_slice(&other.samples);
    }

    pub fn scaled(&self, volume: f32) -> Self {
        let volume = volume.clamp(0.0, 1.0);
        Self {
            samples: self
                .samples
                .iter()
                .map(|sample| (*sample as f32 * volume).round() as i16)
                .collect(),
            sample_rate: self.sample_rate,
        }
    }

    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = (self.samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&self.sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(self.sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in &self.samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    pub fn write_wav(&self, path: &Path) -> io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(&self.to_wav())?;
        file.sync_all()
    }

    pub fn peak(&self) -> i16 {
        self.samples
            .iter()
            .copied()
            .map(i16::abs)
            .max()
            .unwrap_or(0)
    }
}

pub struct Synth {
    seed: u64,
}

impl Synth {
    pub fn new(seed: u64) -> Self {
        Self {
            seed: if seed == 0 { 0x5DEECE66D } else { seed },
        }
    }

    fn random(&mut self) -> f32 {
        let mut x = self.seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.seed = x;
        ((x >> 40) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
    }

    fn tone(samples: &mut Vec<i16>, freq: f32, duration: f32, amplitude: f32, phase: &mut f32) {
        let count = (duration * SAMPLE_RATE as f32) as usize;
        let step = 2.0 * PI * freq / SAMPLE_RATE as f32;
        for _ in 0..count {
            let envelope = 1.0;
            let value = phase.sin() * amplitude * envelope;
            samples.push((value * i16::MAX as f32) as i16);
            *phase += step;
            if *phase > 2.0 * PI {
                *phase -= 2.0 * PI;
            }
        }
    }

    fn dual_tone(
        &mut self,
        samples: &mut Vec<i16>,
        low: f32,
        high: f32,
        duration: f32,
        amplitude: f32,
    ) {
        let count = (duration * SAMPLE_RATE as f32) as usize;
        let low_step = 2.0 * PI * low / SAMPLE_RATE as f32;
        let high_step = 2.0 * PI * high / SAMPLE_RATE as f32;
        let mut low_phase: f32 = 0.0;
        let mut high_phase: f32 = 0.0;
        let attack = (SAMPLE_RATE as f32 * 0.005) as usize;
        let release = (SAMPLE_RATE as f32 * 0.01) as usize;
        for index in 0..count {
            let envelope = if index < attack {
                index as f32 / attack as f32
            } else if index + release > count {
                (count - index) as f32 / release as f32
            } else {
                1.0
            };
            let value = (low_phase.sin() + high_phase.sin()) * 0.5 * amplitude * envelope;
            samples.push((value * i16::MAX as f32) as i16);
            low_phase += low_step;
            high_phase += high_step;
        }
    }

    fn silence(samples: &mut Vec<i16>, duration: f32) {
        samples.extend(std::iter::repeat(0).take((duration * SAMPLE_RATE as f32) as usize));
    }

    fn noise(&mut self, samples: &mut Vec<i16>, duration: f32, amplitude: f32, tilt: f32) {
        let count = (duration * SAMPLE_RATE as f32) as usize;
        let mut previous = 0.0;
        for index in 0..count {
            let white = self.random();
            previous = previous * (1.0 - tilt) + white * tilt;
            let envelope = (1.0 - index as f32 / count as f32).max(0.0);
            let value = (white * 0.35 + previous * 0.65) * amplitude * envelope;
            samples.push((value.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
        }
    }

    fn sweep(
        &mut self,
        samples: &mut Vec<i16>,
        start: f32,
        end: f32,
        duration: f32,
        amplitude: f32,
    ) {
        let count = (duration * SAMPLE_RATE as f32) as usize;
        let mut phase = 0.0f32;
        for index in 0..count {
            let t = index as f32 / count as f32;
            let freq = start + (end - start) * t;
            phase += 2.0 * PI * freq / SAMPLE_RATE as f32;
            let envelope = (PI * t).sin().max(0.0);
            samples.push((phase.sin() * amplitude * envelope * i16::MAX as f32) as i16);
        }
    }

    pub fn dial(&mut self, digits: &str) -> Pcm {
        let mut samples = Vec::new();
        for digit in digits.chars() {
            let (low, high) = match digit {
                '1' => (697.0, 1209.0),
                '2' => (697.0, 1336.0),
                '3' => (697.0, 1477.0),
                '4' => (770.0, 1209.0),
                '5' => (770.0, 1336.0),
                '6' => (770.0, 1477.0),
                '7' => (852.0, 1209.0),
                '8' => (852.0, 1336.0),
                '9' => (852.0, 1477.0),
                '*' => (941.0, 1209.0),
                '0' => (941.0, 1336.0),
                '#' => (941.0, 1477.0),
                _ => (440.0, 480.0),
            };
            self.dual_tone(&mut samples, low, high, 0.075, 0.55);
            Self::silence(&mut samples, 0.045);
        }
        Pcm::new(samples)
    }

    pub fn ringback(&mut self) -> Pcm {
        let mut samples = Vec::new();
        self.dual_tone(&mut samples, 440.0, 480.0, 1.6, 0.45);
        Pcm::new(samples)
    }

    pub fn negotiate(&mut self, profile: ModemProfile) -> Pcm {
        let mut samples = Vec::new();
        let rounds = match profile {
            ModemProfile::Bell103 => 1,
            ModemProfile::V22bis | ModemProfile::V32 => 2,
            _ => 3,
        };
        self.dual_tone(&mut samples, 2225.0, 2225.0, 0.32, 0.35);
        Self::silence(&mut samples, 0.08);
        for round in 0..rounds {
            let base = 980.0 + round as f32 * 240.0;
            self.sweep(&mut samples, base, base + 620.0, 0.18, 0.35);
            self.sweep(&mut samples, base + 620.0, base + 120.0, 0.18, 0.35);
            Self::silence(&mut samples, 0.04);
        }
        self.noise(&mut samples, 0.42, 0.4, 0.08);
        Self::silence(&mut samples, 0.06);
        self.dual_tone(&mut samples, 1200.0, 2400.0, 0.12, 0.3);
        Self::silence(&mut samples, 0.04);
        self.dual_tone(&mut samples, 2400.0, 1200.0, 0.12, 0.3);
        self.noise(&mut samples, 0.3, 0.32, 0.15);
        Pcm::new(samples)
    }

    pub fn connected(&mut self) -> Pcm {
        let mut samples = Vec::new();
        let mut phase = 0.0;
        for (freq, duration) in [(659.25, 0.09), (880.0, 0.09), (1318.5, 0.18)] {
            Self::tone(&mut samples, freq, duration, 0.35, &mut phase);
            Self::silence(&mut samples, 0.02);
        }
        Pcm::new(samples)
    }

    pub fn busy(&mut self) -> Pcm {
        let mut samples = Vec::new();
        for _ in 0..3 {
            self.dual_tone(&mut samples, 480.0, 620.0, 0.45, 0.5);
            Self::silence(&mut samples, 0.45);
        }
        Pcm::new(samples)
    }

    pub fn disconnect(&mut self) -> Pcm {
        let mut samples = Vec::new();
        self.sweep(&mut samples, 1800.0, 280.0, 0.45, 0.35);
        self.noise(&mut samples, 0.28, 0.35, 0.1);
        Self::silence(&mut samples, 0.08);
        Pcm::new(samples)
    }

    pub fn handshake(&mut self, profile: ModemProfile, dial: &str, include_ringback: bool) -> Pcm {
        let mut combined = self.dial(dial);
        if include_ringback {
            combined.append(&self.ringback());
        }
        combined.append(&self.negotiate(profile));
        combined.append(&self.connected());
        combined
    }

    pub fn cue(&mut self, cue: Cue, profile: ModemProfile) -> Pcm {
        match cue {
            Cue::Dial => self.dial("5550199"),
            Cue::Ringback => self.ringback(),
            Cue::Negotiate => self.negotiate(profile),
            Cue::Connected => self.connected(),
            Cue::Busy => self.busy(),
            Cue::Disconnect => self.disconnect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioPlayer {
    pub enabled: bool,
    pub volume: f32,
    pub seed: u64,
    directory: PathBuf,
}

impl AudioPlayer {
    pub fn new(enabled: bool, volume: f32, seed: u64) -> Self {
        Self {
            enabled,
            volume,
            seed,
            directory: std::env::temp_dir().join(format!("dialupfs-audio-{}", std::process::id())),
        }
    }

    pub fn play(&self, pcm: &Pcm) -> io::Result<Option<Child>> {
        if !self.enabled {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.directory)?;
        let path = self
            .directory
            .join(format!("cue-{}.wav", pcm.samples.len()));
        pcm.scaled(self.volume).write_wav(&path)?;
        let player = if cfg!(target_os = "macos") {
            "afplay"
        } else {
            "aplay"
        };
        let child = Command::new(player)
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(child) => Ok(Some(child)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn play_cue(&self, cue: Cue, profile: ModemProfile) -> io::Result<Option<Child>> {
        if !self.enabled {
            return Ok(None);
        }
        let mut synth = Synth::new(self.seed);
        self.play(&synth.cue(cue, profile))
    }

    pub fn play_handshake(
        &self,
        profile: ModemProfile,
        dial: &str,
        include_ringback: bool,
    ) -> io::Result<Option<Child>> {
        if !self.enabled {
            return Ok(None);
        }
        let mut synth = Synth::new(self.seed);
        self.play(&synth.handshake(profile, dial, include_ringback))
    }

    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub fn estimate_handshake(
    profile: ModemProfile,
    dial: &str,
    include_ringback: bool,
) -> std::time::Duration {
    let mut synth = Synth::new(1);
    synth.handshake(profile, dial, include_ringback).duration()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_valid_and_pcm_is_non_silent() {
        let mut synth = Synth::new(42);
        let pcm = synth.dial("5550199");
        let wav = pcm.to_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert!(pcm.peak() > 10_000);
        assert!(pcm.duration().as_secs_f64() > 0.5);
    }

    #[test]
    fn every_cue_generates_audio() {
        let mut synth = Synth::new(7);
        for cue in [
            Cue::Dial,
            Cue::Ringback,
            Cue::Negotiate,
            Cue::Connected,
            Cue::Busy,
            Cue::Disconnect,
        ] {
            let pcm = synth.cue(cue, ModemProfile::V90);
            assert!(!pcm.samples.is_empty(), "{} was silent", cue.name());
            assert!(pcm.peak() > 0);
        }
    }

    #[test]
    fn negotiation_gets_more_elaborate_with_faster_modems() {
        let mut synth = Synth::new(1);
        let slow = synth.negotiate(ModemProfile::Bell103);
        let fast = synth.negotiate(ModemProfile::V92);
        assert!(fast.samples.len() > slow.samples.len());
    }

    #[test]
    fn deterministic_seed_reproduces_noise() {
        let a = Synth::new(99).negotiate(ModemProfile::V34);
        let b = Synth::new(99).negotiate(ModemProfile::V34);
        assert_eq!(a.samples, b.samples);
    }

    #[test]
    fn volume_scaling_clamps_and_reduces_peak() {
        let mut synth = Synth::new(3);
        let pcm = synth.connected();
        let quiet = pcm.scaled(0.1);
        assert!(quiet.peak() < pcm.peak());
        assert!(pcm.scaled(2.0).peak() <= pcm.peak());
    }

    #[test]
    fn handshake_is_longer_than_a_second() {
        assert!(estimate_handshake(ModemProfile::V90, "5550199", true).as_secs_f64() > 1.0);
    }
}
