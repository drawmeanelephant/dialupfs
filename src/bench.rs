use crate::clock::Clock;
use crate::config::Config;
use crate::link::Link;
use crate::modem::{ConnectionState, Modem};
use crate::profile::LineRates;
use crate::scheduler::Overhead;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Throughput {
    pub bytes: u64,
    pub duration_ms: f64,
    pub bytes_per_second: f64,
    pub bits_per_second: f64,
}

impl Throughput {
    pub fn new(bytes: u64, duration: Duration) -> Self {
        let seconds = duration.as_secs_f64();
        let bytes_per_second = if seconds > 0.0 {
            bytes as f64 / seconds
        } else {
            f64::INFINITY
        };
        Self {
            bytes,
            duration_ms: seconds * 1000.0,
            bytes_per_second,
            bits_per_second: bytes_per_second * 8.0,
        }
    }

    pub fn ratio_to(&self, bits_per_second: u64) -> f64 {
        if bits_per_second == 0 {
            0.0
        } else {
            self.bits_per_second / bits_per_second as f64
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReport {
    pub profile: String,
    pub nominal_download_bps: u64,
    pub nominal_upload_bps: u64,
    pub payload_bytes: u64,
    pub sequential_read: Option<Throughput>,
    pub sequential_write: Option<Throughput>,
    pub aggregate_concurrent: Option<Throughput>,
    pub unthrottled_read: Option<Throughput>,
    pub unthrottled_write: Option<Throughput>,
    pub negotiation_ms: f64,
    pub simulated_latency_ms: f64,
    pub estimated_completion_seconds: f64,
    pub strict: bool,
    pub direct_io: bool,
    pub notes: Vec<String>,
}

impl BenchReport {
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("dialupfs benchmark\n");
        out.push_str(&format!(
            "profile: {} (down {} / up {})\n",
            self.profile, self.nominal_download_bps, self.nominal_upload_bps
        ));
        out.push_str(&format!("payload: {} bytes\n", self.payload_bytes));
        out.push_str(&format!("negotiation: {:.1} ms\n", self.negotiation_ms));
        out.push_str(&format!(
            "simulated latency: {:.1} ms\n",
            self.simulated_latency_ms
        ));
        out.push_str(&format!(
            "estimated completion: {:.2} s\n\n",
            self.estimated_completion_seconds
        ));
        if let Some(read) = &self.sequential_read {
            out.push_str(&format!(
                "sequential read:  {:>10.1} B/s ({:>10.1} bit/s, {:.1}% of line)\n",
                read.bytes_per_second,
                read.bits_per_second,
                read.ratio_to(self.nominal_download_bps) * 100.0
            ));
        }
        if let Some(write) = &self.sequential_write {
            out.push_str(&format!(
                "sequential write: {:>10.1} B/s ({:>10.1} bit/s, {:.1}% of line)\n",
                write.bytes_per_second,
                write.bits_per_second,
                write.ratio_to(self.nominal_upload_bps) * 100.0
            ));
        }
        if let Some(aggregate) = &self.aggregate_concurrent {
            out.push_str(&format!(
                "aggregate:        {:>10.1} B/s ({:>10.1} bit/s)\n",
                aggregate.bytes_per_second, aggregate.bits_per_second
            ));
        }
        if let Some(read) = &self.unthrottled_read {
            out.push_str(&format!(
                "backing read:     {:>10.1} B/s (unthrottled)\n",
                read.bytes_per_second
            ));
        }
        if let Some(write) = &self.unthrottled_write {
            out.push_str(&format!(
                "backing write:    {:>10.1} B/s (unthrottled)\n",
                write.bytes_per_second
            ));
        }
        out.push_str(&format!(
            "\nmode: {}{}\n",
            if self.strict { "strict" } else { "best effort" },
            if self.direct_io { ", direct I/O" } else { "" }
        ));
        for note in &self.notes {
            out.push_str(&format!("note: {note}\n"));
        }
        out
    }
}

pub struct BenchOptions {
    pub payload_bytes: u64,
    pub threads: usize,
    pub include_backing: bool,
    pub strict: bool,
    pub direct_io: bool,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            payload_bytes: 64 * 1024,
            threads: 4,
            include_backing: true,
            strict: false,
            direct_io: false,
        }
    }
}

pub fn run_filesystem_benchmark(
    source: &Path,
    mountpoint: Option<&Path>,
    config: &Config,
    options: BenchOptions,
) -> std::io::Result<BenchReport> {
    let rates = config.rates();
    let payload = options.payload_bytes.max(1);
    let mut notes = Vec::new();
    let target = mountpoint.unwrap_or(source);
    if mountpoint.is_none() {
        notes.push("no mounted volume supplied; measured the backing directory directly".into());
    }
    let file_name = format!(".dialupfs-bench-{}", std::process::id());
    let path = target.join(&file_name);
    let data = vec![0x5Au8; payload as usize];

    let write_start = Instant::now();
    let mut file = std::fs::File::create(&path)?;
    file.write_all(&data)?;
    file.sync_all()?;
    drop(file);
    let write_elapsed = write_start.elapsed();

    let mut read_back = Vec::with_capacity(payload as usize);
    let read_start = Instant::now();
    let mut file = std::fs::File::open(&path)?;
    file.read_to_end(&mut read_back)?;
    let read_elapsed = read_start.elapsed();
    let _ = std::fs::remove_file(&path);
    if read_back != data {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "benchmark verification failed: read data differs from written data",
        ));
    }

    let aggregate = if options.threads > 1 {
        let chunk = vec![0x5Au8; (payload as usize / options.threads).max(1)];
        let start = Instant::now();
        let mut handles = Vec::new();
        for index in 0..options.threads {
            let path = target.join(format!("{file_name}-{index}"));
            let chunk = chunk.clone();
            handles.push(std::thread::spawn(move || -> std::io::Result<()> {
                let mut file = std::fs::File::create(&path)?;
                file.write_all(&chunk)?;
                file.sync_all()?;
                drop(file);
                let mut read_back = Vec::new();
                std::fs::File::open(&path)?.read_to_end(&mut read_back)?;
                let _ = std::fs::remove_file(&path);
                if read_back != chunk {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "concurrent verification failed",
                    ));
                }
                Ok(())
            }));
        }
        for handle in handles {
            handle
                .join()
                .map_err(|_| std::io::Error::other("benchmark worker panicked"))??;
        }
        Some(Throughput::new(
            chunk.len() as u64 * options.threads as u64 * 2,
            start.elapsed(),
        ))
    } else {
        None
    };

    let (unthrottled_read, unthrottled_write) = if options.include_backing && mountpoint.is_some() {
        let backing_path = source.join(&file_name);
        let start = Instant::now();
        let mut file = std::fs::File::create(&backing_path)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        let write_elapsed = start.elapsed();
        let mut sink = Vec::with_capacity(payload as usize);
        let start = Instant::now();
        std::fs::File::open(&backing_path)?.read_to_end(&mut sink)?;
        let read_elapsed = start.elapsed();
        let _ = std::fs::remove_file(&backing_path);
        (
            Some(Throughput::new(payload, read_elapsed)),
            Some(Throughput::new(payload, write_elapsed)),
        )
    } else {
        (None, None)
    };

    let nominal = rates;
    let estimate = payload as f64 * 8.0 / nominal.download_bps as f64;
    Ok(BenchReport {
        profile: config.profile.name().to_string(),
        nominal_download_bps: nominal.download_bps,
        nominal_upload_bps: nominal.upload_bps,
        payload_bytes: payload,
        sequential_read: Some(Throughput::new(payload, read_elapsed)),
        sequential_write: Some(Throughput::new(payload, write_elapsed)),
        aggregate_concurrent: aggregate,
        unthrottled_read,
        unthrottled_write,
        negotiation_ms: config.handshake.connect_delay().as_secs_f64() * 1000.0,
        simulated_latency_ms: config.latency_ms as f64 + config.jitter_ms as f64 / 2.0,
        estimated_completion_seconds: estimate,
        strict: options.strict,
        direct_io: options.direct_io,
        notes,
    })
}

pub fn run_scheduler_benchmark(
    clock: Arc<dyn Clock>,
    rates: LineRates,
    payload: u64,
    threads: usize,
    overhead: Overhead,
) -> BenchReport {
    let modem = Modem::new(
        clock.clone(),
        crate::profile::ModemProfile::V90,
        overhead,
        crate::modem::DropPolicy::default(),
    );
    modem.connect().unwrap();
    modem.scheduler().set_rates(rates);
    let link = Arc::new(Link::new(
        clock.clone(),
        modem.clone(),
        Duration::ZERO,
        Duration::ZERO,
        1,
    ));

    let start = clock.now();
    let transfer = link.download(payload);
    let _ = transfer;
    let read_elapsed = clock.now() - start;

    let start = clock.now();
    let transfer = link.upload(payload);
    let _ = transfer;
    let write_elapsed = clock.now() - start;

    let start = clock.now();
    let mut handles = Vec::new();
    for _ in 0..threads {
        let link = link.clone();
        handles.push(std::thread::spawn(move || {
            link.download(payload);
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let aggregate_elapsed = clock.now() - start;
    let stats = modem.stats(None, None);
    let mut notes = Vec::new();
    if stats.state != ConnectionState::Connected {
        notes.push("connection was not in CONNECTED state".to_string());
    }
    notes.push("measured through the virtual-time scheduler with an injected clock".to_string());
    BenchReport {
        profile: "virtual".to_string(),
        nominal_download_bps: rates.download_bps,
        nominal_upload_bps: rates.upload_bps,
        payload_bytes: payload,
        sequential_read: Some(Throughput::new(payload, read_elapsed)),
        sequential_write: Some(Throughput::new(payload, write_elapsed)),
        aggregate_concurrent: Some(Throughput::new(
            payload.saturating_mul(threads as u64),
            aggregate_elapsed,
        )),
        unthrottled_read: None,
        unthrottled_write: None,
        negotiation_ms: 0.0,
        simulated_latency_ms: 0.0,
        estimated_completion_seconds: payload as f64 * 8.0 / rates.download_bps as f64,
        strict: false,
        direct_io: true,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::profile::ModemProfile;

    #[test]
    fn scheduler_benchmark_matches_nominal_line_rate() {
        let clock = FakeClock::new();
        let rates = ModemProfile::V34.rates();
        let report = run_scheduler_benchmark(clock, rates, 4_200, 4, Overhead::default());
        let read = report.sequential_read.unwrap();
        assert!((read.ratio_to(rates.download_bps) - 1.0).abs() < 0.01);
        let aggregate = report.aggregate_concurrent.unwrap();
        assert!((aggregate.bits_per_second - rates.download_bps as f64).abs() < 1.0);
        assert!(report.estimated_completion_seconds > 0.0);
    }

    #[test]
    fn filesystem_benchmark_roundtrip_verifies_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new(dir.path().to_path_buf(), dir.path().join("mnt"));
        config.profile = ModemProfile::V90;
        let report = run_filesystem_benchmark(
            dir.path(),
            None,
            &config,
            BenchOptions {
                payload_bytes: 32 * 1024,
                threads: 2,
                include_backing: false,
                strict: false,
                direct_io: false,
            },
        )
        .unwrap();
        assert!(report.sequential_read.is_some());
        assert!(report.sequential_write.is_some());
        assert!(report.aggregate_concurrent.is_some());
        assert!(report.notes.iter().any(|note| note.contains("backing")));
        assert!(report.render().contains("dialupfs benchmark"));
    }

    #[test]
    fn throughput_handles_zero_duration() {
        let throughput = Throughput::new(100, Duration::ZERO);
        assert!(throughput.bytes_per_second.is_infinite());
    }
}
