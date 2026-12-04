# dialupfs

**Storage at the speed of yesterday.**

[![CI](https://github.com/drawmeanelephant/dialupfs/actions/workflows/ci.yml/badge.svg)](https://github.com/drawmeanelephant/dialupfs/actions/workflows/ci.yml)

dialupfs is a userspace filesystem that exposes an existing local directory as
a mounted volume while reproducing the operational characteristics of a
late-1990s dial-up Internet connection. It is a functional passthrough
filesystem first and a modem simulator second. Files remain ordinary files in
the backing directory; only the path through the mount is slow.

The project is genuinely functional, technically rigorous, and completely
unnecessary.

```console
$ dialupfs mount ~/archive ~/mnt/archive --modem v90 --sound
dialupfs: v90 mounted at /Users/you/mnt/archive (56.0 kbit/s down / 33.6 kbit/s up)
dialupfs: control socket /tmp/dialupfs-1f2e3d4c5b6a7980.sock, press Ctrl-C to hang up
```

```console
$ dialupfs status ~/mnt/archive
dialupfs status
  state:            CONNECTED
  profile:          v90
  negotiated:       56.0 kbit/s down / 33.6 kbit/s up
  transferred:      12.50 KiB down / 3.25 KiB up
  observed:         54.2 kbit/s down / 31.8 kbit/s up
  session:          2m 14s
  sessions:         1
  dropped:          0
```

## Why

Modern storage is unreasonably fast. A directory on a local SSD can sustain
gigabytes per second with sub-millisecond latency. This is convenient, but it
deprives users of the anticipation, uncertainty, and enforced patience that
defined networked computing for an entire generation.

dialupfs restores those conditions without requiring a telephone line, an
ISP account, or a motherboard with an ISA slot.

The simulation is deliberately honest about what it models:

- The modem profiles are **nominal line rates**, not guaranteed historical
  payload throughput.
- Bandwidth is shared across all concurrent operations on the mount.
- Latency is applied per operation, not by sleeping after a callback returns.
- Reads and writes are never intentionally corrupted or silently discarded.
- Simulated failures are opt-in and deterministic when seeded.

## Features

- FUSE passthrough filesystem for macOS (macFUSE) and Linux (FUSE 3).
- Platform-specific mounting: libfuse on macOS, pure-Rust mounting on Linux.
- Apple Silicon is a first-class target.
- Descriptor-relative path resolution keeps operations inside the backing
  directory and handles symlinks explicitly.
- Inode and open-handle tracking survives renames, unlinks, and concurrent
  access.
- Read-only mode is enforced both in the filesystem and in the mount options.
- Optional direct-I/O strict mode disables kernel caching paths that could
  otherwise bypass throttling.
- Modem profiles: Bell 103, V.22bis, V.32, V.32bis, V.34, V.90, V.92.
- Independent downstream and upstream rates with an aggregate virtual-time
  scheduler.
- Configurable latency, jitter, protocol overhead, handshake delay, busy
  signals, and deterministic connection failures.
- Explicit connection state machine with reconnect support.
- Local JSON control socket for `status`, `hangup`, `reconnect`, profile, and
  rate changes.
- Original generated PCM audio: DTMF dialing, ringback, negotiation, connect,
  busy, and disconnect cues.
- Deterministic fake-clock tests and a benchmark mode that does not require a
  mount.

## Installation

See [INSTALL.md](INSTALL.md) for platform-specific instructions.

```sh
cargo install --path .
```

## Usage

```text
dialupfs mount <source> <mountpoint> [options]
dialupfs unmount <mountpoint>
dialupfs status [mountpoint]
dialupfs profiles
dialupfs benchmark <path> [--mountpoint <mountpoint>]
dialupfs hangup <mountpoint>
dialupfs reconnect <mountpoint>
dialupfs sound --output <file.wav> [--cue handshake] [--modem v90]
```

### Modem options

| Option | Description |
| --- | --- |
| `--modem v90` | Select a profile (`bell103`, `v22bis`, `v32`, `v32bis`, `v34`, `v90`, `v92`). |
| `--download-bps` | Override the downstream rate. |
| `--upload-bps` | Override the upstream rate. |
| `--latency-ms` | Add per-operation latency. |
| `--jitter-ms` | Add deterministic bounded jitter. |
| `--handshake off\|fast\|full` | Control connection establishment delay. |
| `--sound` | Play generated modem audio through the system audio device. |
| `--strict` | Request direct I/O and disable kernel readahead/caching paths. |
| `--drop-rate 0.0..1.0` | Opt in to deterministic connection failures. |
| `--seed` | Seed jitter, failures, and audio synthesis. |
| `--read-only` | Reject all mutations. |
| `--overhead` | Charge per-operation protocol/framing bytes to the link. |

### Connection state

```text
DISCONNECTED -> DIALING -> NEGOTIATING -> CONNECTED -> HANGING_UP
      ^             |            |             |
      |             v            v             v
      +---------- ERROR <---- RECONNECTING <---+
```

`dialupfs hangup <mountpoint>` moves a live session to `DISCONNECTED`.
`dialupfs reconnect <mountpoint>` creates a new session, increments the
reconnect counter, and preserves the mount.

The control socket speaks newline-delimited JSON. It is created in
`$XDG_RUNTIME_DIR` or the system temporary directory, with a path derived from
the canonical mountpoint unless `--control-socket` is supplied.

```sh
printf '{"command":"status"}\n' | nc -U /tmp/dialupfs-<hash>.sock
```

## Benchmarking

`dialupfs benchmark` can measure either a mounted volume or the scheduler
directly. The scheduler mode is deterministic, needs no FUSE, and completes in
microseconds:

```console
$ dialupfs benchmark /tmp --scheduler-only --modem v34 --bytes 4200 --threads 4
dialupfs benchmark
profile: virtual (down 33600 / up 33600)
payload: 4200 bytes
...
sequential read:      4200.0 B/s (   33600.0 bit/s, 100.0% of line)
sequential write:     4200.0 B/s (   33600.0 bit/s, 100.0% of line)
aggregate:            4200.0 B/s (   33600.0 bit/s)
```

When given a mountpoint, the benchmark:

1. Writes a payload to the mounted filesystem.
2. Reads it back and verifies every byte.
3. Repeats the operation concurrently.
4. Runs the same workload against the backing directory for comparison.
5. Reports sequential read, sequential write, aggregate, negotiation,
   latency, and estimated completion time.

Extremely poor throughput is a **successful** benchmark result when it matches
the selected profile.

## Caching and strict mode

Kernel caching is the main way a throttled filesystem can appear fast:

- A write may be acknowledged from the page cache before it reaches the
  filesystem.
- A read may be satisfied from cache without a FUSE request.
- Readahead can fetch data ahead of the application's actual reads.
- On macOS, unified buffer cache behavior can differ from Linux page cache
  behavior, and macFUSE may report cached operations differently.
- `flush` is called on each `close()`, but there may be multiple flushes per
  open and no guarantee that a flush occurs.

`--strict` sets `FOPEN_DIRECT_IO` on opened files, requests zero readahead, and
avoids macOS `defer_permissions`. This is the closest supported mode to
"every byte crosses the simulated link." Even in strict mode, metadata
operations, directory snapshots, and already-open descriptors may be serviced
by the kernel according to platform rules. The benchmark notes these
limitations rather than hiding them.

The scheduling architecture avoids the opposite problem: the link does not
sleep for an arbitrary duration after each FUSE callback. Each read or write
atomically reserves a slice of aggregate virtual link time, then waits until
the reservation completes. Concurrent operations share one link.

## Correctness and safety

- Path resolution is descriptor-relative. Every component is validated and
  opened with `O_NOFOLLOW`; the resolver never concatenates an untrusted
  absolute path.
- Symlinks are exposed as symlinks. Their targets may point outside the
  backing directory, matching normal filesystem semantics, but the filesystem
  itself does not follow them for path traversal.
- Renames update the inode's location while preserving open handles. If the
  destination is replaced, its old inode is retired.
- Read-only mode rejects `create`, `mkdir`, `unlink`, `rmdir`, `rename`,
  `link`, `symlink`, `mknod`, `setattr`, and write opens with `EROFS`.
- Mounting is refused when the source and mountpoint are the same, when the
  mountpoint is inside the source, or when the source is already a mountpoint.
- `fsync` uses `F_FULLFSYNC` on macOS where available and `fsync` elsewhere.
- Temporary benchmark files are removed after verification.

## Testing

```sh
cargo test
```

The default suite uses a fake clock. It covers:

- Per-profile rate enforcement in both directions.
- Aggregate bandwidth sharing across threads.
- Deterministic jitter and connection failures.
- Concurrent file creation, writes, truncation, rename, and deletion.
- Interrupted and overlapping writes.
- Open handles across rename and unlink.
- Path containment and read-only enforcement.
- Connection state transitions, reconnects, and statistics.
- Control socket protocol behavior.
- PCM generation, WAV encoding, and benchmark calculations.

Real FUSE mount tests live in `tests/mount.rs`. They are compiled everywhere
but ignored unless both `DIALUPFS_FUSE_TESTS=1` and working FUSE infrastructure
are present:

```sh
DIALUPFS_FUSE_TESTS=1 cargo test --test mount -- --ignored --test-threads=1
```

CI runs the normal suite on Linux and macOS, and runs real mount tests on
Linux when `/dev/fuse` is available. macOS mount tests are provided for local
verification because hosted macOS runners do not provide a usable macFUSE
kernel extension.

## Performance Degradation Roadmap

- [x] Bell 103 through V.92 line-rate profiles.
- [x] Aggregate virtual-time scheduler.
- [x] Latency and deterministic jitter.
- [x] Optional protocol overhead.
- [x] Busy signals and seeded failures.
- [x] Session tracking and reconnects.
- [x] Original PCM handshake audio.
- [ ] Acoustic coupler mode with 110/300 baud asymmetric fallback.
- [ ] Call waiting interruption simulation.
- [ ] Long-distance echo and audible line noise mixed into transfers.
- [ ] Per-byte CRC errors that trigger retries rather than corruption.
- [ ] PPP negotiation with configurable MTU and MRU.
- [ ] A `--aol` mode that says "You've got mail" after successful writes.
- [ ] A screensaver that shows the modem lights during large copies.

## Known Performance Improvements

- Kernel page cache may make repeated reads faster than the configured line
  rate unless `--strict` is used.
- `mmap` writes can be coalesced before they reach FUSE.
- `cp`, Finder, and file managers may issue metadata requests that are not
  charged as payload bytes.
- On macOS, `F_FULLFSYNC` can make `fsync` slower than the simulated link.
- Larger `--bytes` benchmark payloads amortize fixed overhead and produce
  measurements closer to the nominal rate.
- The scheduler is work-conserving: when no transfer is active, a new
  operation can use the full link immediately.

## Frequently Encountered Inconveniences

**Why does copying a 1 MB file take longer than my original 56k modem?**
Because the line rate is the point, and because protocol overhead, metadata,
and filesystem semantics are not free.

**Why does the first read feel fast?**
It may be cached. Use `--strict` and a cold file to measure throttled traffic.

**Why is the mount still responsive after `hangup`?**
The mount remains present so you can inspect it. Filesystem operations may
return errors or wait for a reconnect; `reconnect` restores service.

**Why is audio optional?**
Not everyone wants a V.90 handshake in an open office. Use `--sound` only when
the experience is the objective.

**Did dialupfs corrupt my file?**
It should not. Writes go through the passthrough core and are verified by the
test suite. If a backing file is wrong, that is a bug, not a feature.

**Can I use it for real work?**
You can. Whether you should is between you and your remaining patience.

## Architecture

```text
src/
  fs/mod.rs       descriptor-relative passthrough core
  fs/sys.rs       platform syscall wrappers (macOS/Linux)
  fs/fuse.rs      fuser adapter, mount options, strict direct I/O
  mount.rs        mount lifecycle, control server, signal handling
  scheduler.rs    aggregate virtual-time bandwidth scheduler
  modem.rs        connection state machine, sessions, statistics
  link.rs         per-operation latency/jitter and directional charging
  clock.rs        system and injectable fake clocks
  profile.rs      modem profile database
  audio.rs        original PCM synthesis and WAV playback
  control.rs      Unix-domain JSON control socket
  bench.rs        throttled and unthrottled benchmark reporting
  config.rs       runtime configuration
  main.rs         CLI
```

## License

MIT. See [LICENSE](LICENSE).