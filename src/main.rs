use clap::{Args, Parser, Subcommand};
use dialupfs::audio::{AudioPlayer, Cue};
use dialupfs::bench::{self, BenchOptions};
use dialupfs::config::{socket_for_mount, Config, HandshakeMode};
use dialupfs::control::{self, ControlRequest};
use dialupfs::modem::{format_duration, Modem};
use dialupfs::mount::{self, MountedVolume};
use dialupfs::profile::ModemProfile;
use dialupfs::scheduler::{human_rate, Overhead};
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "dialupfs",
    version,
    about = "Storage at the speed of yesterday.",
    long_about = "dialupfs exposes a local directory through FUSE while simulating a historical dial-up modem.\n\nStorage at the speed of yesterday."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Mount a backing directory through a simulated modem")]
    Mount(MountArgs),
    #[command(about = "Unmount a dialupfs volume")]
    Unmount(UnmountArgs),
    #[command(about = "Show connection status and transfer statistics")]
    Status(StatusArgs),
    #[command(about = "List available modem profiles")]
    Profiles,
    #[command(about = "Measure throttled throughput against the backing filesystem")]
    Benchmark(BenchmarkArgs),
    #[command(about = "Drop the simulated carrier without unmounting")]
    Hangup(MountpointArg),
    #[command(about = "Reconnect a dropped session")]
    Reconnect(MountpointArg),
    #[command(about = "Render modem-inspired audio to a WAV file")]
    Sound(SoundArgs),
}

#[derive(Args, Debug)]
struct MountArgs {
    #[arg(value_name = "SOURCE")]
    source: PathBuf,
    #[arg(value_name = "MOUNTPOINT")]
    mountpoint: PathBuf,
    #[arg(long, default_value = "v90", value_name = "PROFILE")]
    modem: String,
    #[arg(long, value_name = "BPS")]
    download_bps: Option<u64>,
    #[arg(long, value_name = "BPS")]
    upload_bps: Option<u64>,
    #[arg(long, default_value_t = 0, value_name = "MS")]
    latency_ms: u64,
    #[arg(long, default_value_t = 0, value_name = "MS")]
    jitter_ms: u64,
    #[arg(long, default_value = "fast", value_name = "MODE")]
    handshake: String,
    #[arg(long, default_value_t = false)]
    sound: bool,
    #[arg(long, default_value_t = 0.6, value_name = "LEVEL")]
    volume: f32,
    #[arg(long, default_value_t = false)]
    strict: bool,
    #[arg(long, default_value_t = 0.0, value_name = "RATE")]
    drop_rate: f64,
    #[arg(long, default_value_t = 0, value_name = "SEED")]
    seed: u64,
    #[arg(long, default_value_t = false)]
    read_only: bool,
    #[arg(long, default_value_t = false)]
    overhead: bool,
    #[arg(long, value_name = "PATH")]
    control_socket: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    no_connect: bool,
}

#[derive(Args, Debug)]
struct UnmountArgs {
    #[arg(value_name = "MOUNTPOINT")]
    mountpoint: PathBuf,
}

#[derive(Args, Debug)]
struct StatusArgs {
    #[arg(value_name = "MOUNTPOINT")]
    mountpoint: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    json: bool,
    #[arg(long, value_name = "PATH")]
    control_socket: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct BenchmarkArgs {
    #[arg(value_name = "PATH")]
    path: PathBuf,
    #[arg(long, value_name = "MOUNTPOINT")]
    mountpoint: Option<PathBuf>,
    #[arg(long, default_value_t = 65_536, value_name = "BYTES")]
    bytes: u64,
    #[arg(long, default_value_t = 4, value_name = "N")]
    threads: usize,
    #[arg(long, default_value = "v90", value_name = "PROFILE")]
    modem: String,
    #[arg(long, value_name = "BPS")]
    download_bps: Option<u64>,
    #[arg(long, value_name = "BPS")]
    upload_bps: Option<u64>,
    #[arg(long, default_value_t = 0, value_name = "MS")]
    latency_ms: u64,
    #[arg(long, default_value_t = 0, value_name = "MS")]
    jitter_ms: u64,
    #[arg(long, default_value_t = false)]
    strict: bool,
    #[arg(long, default_value_t = false)]
    direct_io: bool,
    #[arg(long, default_value_t = false)]
    scheduler_only: bool,
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[derive(Args, Debug)]
struct MountpointArg {
    #[arg(value_name = "MOUNTPOINT")]
    mountpoint: PathBuf,
    #[arg(long, value_name = "PATH")]
    control_socket: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct SoundArgs {
    #[arg(long, default_value = "v90", value_name = "PROFILE")]
    modem: String,
    #[arg(long, value_name = "PATH")]
    output: PathBuf,
    #[arg(long, default_value = "handshake", value_name = "CUE")]
    cue: String,
    #[arg(long, default_value_t = 42, value_name = "SEED")]
    seed: u64,
    #[arg(long, default_value_t = false)]
    play: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dialupfs: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Mount(args) => cmd_mount(args)?,
        Command::Unmount(args) => mount::unmount(&args.mountpoint)?,
        Command::Status(args) => cmd_status(args)?,
        Command::Profiles => cmd_profiles(),
        Command::Benchmark(args) => cmd_benchmark(args)?,
        Command::Hangup(args) => cmd_control(args, ControlRequest::Hangup)?,
        Command::Reconnect(args) => cmd_control(args, ControlRequest::Reconnect)?,
        Command::Sound(args) => cmd_sound(args)?,
    }
    Ok(())
}

fn parse_profile(value: &str) -> Result<ModemProfile, Box<dyn std::error::Error>> {
    value.parse().map_err(|error: String| error.into())
}

fn cmd_mount(args: MountArgs) -> Result<(), Box<dyn std::error::Error>> {
    let profile = parse_profile(&args.modem)?;
    let handshake = HandshakeMode::parse(&args.handshake)?;
    let mut config = Config::new(args.source, args.mountpoint);
    config.profile = profile;
    config.download_bps = args.download_bps;
    config.upload_bps = args.upload_bps;
    config.latency_ms = args.latency_ms;
    config.jitter_ms = args.jitter_ms;
    config.handshake = handshake;
    config.sound.enabled = args.sound;
    config.sound.volume = args.volume;
    config.strict = args.strict;
    config.drop_policy.drop_rate = args.drop_rate.clamp(0.0, 1.0);
    config.drop_policy.seed = args.seed;
    config.drop_policy.enabled = args.drop_rate > 0.0;
    config.read_only = args.read_only;
    config.overhead = Overhead {
        enabled: args.overhead,
        bytes_per_operation: if args.overhead { 48 } else { 0 },
        framing_ppm: if args.overhead { 20_000 } else { 0 },
    };
    config.control_socket = args
        .control_socket
        .unwrap_or_else(|| socket_for_mount(&config.mountpoint));
    config.connect_on_mount = !args.no_connect;
    let volume = MountedVolume::prepare(config)?;
    volume.run()?;
    Ok(())
}

fn cmd_status(args: StatusArgs) -> Result<(), Box<dyn std::error::Error>> {
    let socket = args
        .control_socket
        .or_else(|| args.mountpoint.as_deref().map(socket_for_mount))
        .unwrap_or_else(|| socket_for_mount(&PathBuf::from(".")));
    let response = control::request(&socket, &ControlRequest::Status).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("{error}\nhint: pass the mountpoint used at mount time, or --control-socket"),
        )
    })?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Ok(());
    }
    let stats = response.stats.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "status response missing stats")
    })?;
    println!("dialupfs status");
    println!("  state:            {}", stats.state);
    println!("  profile:          {}", stats.profile);
    println!(
        "  negotiated:       {} down / {} up",
        human_rate(stats.negotiated_download_bps),
        human_rate(stats.negotiated_upload_bps)
    );
    println!(
        "  transferred:      {} down / {} up",
        human_bytes(stats.bytes_downloaded),
        human_bytes(stats.bytes_uploaded)
    );
    println!(
        "  observed:         {} down / {} up",
        human_rate(stats.observed_download_bps as u64),
        human_rate(stats.observed_upload_bps as u64)
    );
    println!(
        "  session:          {}",
        format_duration(Duration::from_millis(stats.session_duration_ms))
    );
    println!("  sessions:         {}", stats.session_count);
    println!("  dropped:          {}", stats.dropped_connections);
    println!("  busy signals:     {}", stats.busy_signals);
    println!("  reconnects:       {}", stats.reconnects);
    println!("  read only:        {}", stats.read_only);
    println!("  strict:           {}", stats.strict);
    if let Some(mountpoint) = &stats.mountpoint {
        println!("  mountpoint:       {mountpoint}");
    }
    if let Some(source) = &stats.source {
        println!("  source:           {source}");
    }
    if let Some(error) = &stats.last_error {
        println!("  last error:       {error}");
    }
    Ok(())
}

fn cmd_profiles() {
    println!(
        "{:<10} {:>12} {:>12}  DESCRIPTION",
        "PROFILE", "DOWNLOAD", "UPLOAD"
    );
    for profile in ModemProfile::ALL {
        let rates = profile.rates();
        println!(
            "{:<10} {:>12} {:>12}  {}",
            profile.name(),
            human_rate(rates.download_bps),
            human_rate(rates.upload_bps),
            profile.description()
        );
    }
}

fn cmd_benchmark(args: BenchmarkArgs) -> Result<(), Box<dyn std::error::Error>> {
    let profile = parse_profile(&args.modem)?;
    let mut config = Config::new(
        args.path.clone(),
        args.mountpoint.clone().unwrap_or_default(),
    );
    config.profile = profile;
    config.download_bps = args.download_bps;
    config.upload_bps = args.upload_bps;
    config.latency_ms = args.latency_ms;
    config.jitter_ms = args.jitter_ms;
    let options = BenchOptions {
        payload_bytes: args.bytes,
        threads: args.threads.max(1),
        include_backing: true,
        strict: args.strict,
        direct_io: args.direct_io,
    };
    let report = if args.scheduler_only {
        let clock = dialupfs::clock::FakeClock::new();
        bench::run_scheduler_benchmark(
            clock,
            config.rates(),
            args.bytes,
            args.threads.max(1),
            config.overhead,
        )
    } else {
        bench::run_filesystem_benchmark(&args.path, args.mountpoint.as_deref(), &config, options)?
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.render());
    }
    Ok(())
}

fn cmd_control(
    args: MountpointArg,
    request: ControlRequest,
) -> Result<(), Box<dyn std::error::Error>> {
    let socket = args
        .control_socket
        .unwrap_or_else(|| socket_for_mount(&args.mountpoint));
    let response = control::request(&socket, &request)?;
    if !response.ok {
        return Err(response.message.into());
    }
    println!("{}", response.message);
    if let Some(stats) = response.stats {
        println!(
            "state: {}, profile: {}, session: {}",
            stats.state,
            stats.profile,
            format_duration(Duration::from_millis(stats.session_duration_ms))
        );
    }
    Ok(())
}

fn cmd_sound(args: SoundArgs) -> Result<(), Box<dyn std::error::Error>> {
    let profile = parse_profile(&args.modem)?;
    let mut synth = dialupfs::audio::Synth::new(args.seed);
    let pcm = match args.cue.as_str() {
        "handshake" => synth.handshake(profile, "5550199", true),
        "dial" => synth.cue(Cue::Dial, profile),
        "ringback" => synth.cue(Cue::Ringback, profile),
        "negotiate" => synth.cue(Cue::Negotiate, profile),
        "connected" => synth.cue(Cue::Connected, profile),
        "busy" => synth.cue(Cue::Busy, profile),
        "disconnect" => synth.cue(Cue::Disconnect, profile),
        other => {
            return Err(format!(
                "unknown cue `{other}` (handshake, dial, ringback, negotiate, connected, busy, disconnect)"
            )
            .into())
        }
    };
    pcm.write_wav(&args.output)?;
    println!(
        "wrote {} ({:.2}s, {} samples) to {}",
        args.cue,
        pcm.duration().as_secs_f64(),
        pcm.samples.len(),
        args.output.display()
    );
    if args.play {
        let player = AudioPlayer::new(true, 0.8, args.seed);
        player.play(&pcm)?;
    }
    Ok(())
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

#[allow(dead_code)]
fn _assert_modem_type(_: &Modem) {}
