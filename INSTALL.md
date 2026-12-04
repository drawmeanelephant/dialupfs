# Installing dialupfs

dialupfs needs a FUSE implementation at build time and at run time. The
filesystem code, modem simulation, control socket, and tests do not require
network access.

## macOS (Apple Silicon and Intel)

1. Install [macFUSE](https://macfuse.github.io/) 4.x or later. On Apple
   Silicon, approve the system extension in System Settings > Privacy &
   Security and reboot if prompted.
2. Install the Rust toolchain:

   ```sh
   xcode-select --install
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   ```

3. Build and install:

   ```sh
   cargo install --path .
   ```

   On macOS the `fuser` crate links libfuse and discovers macFUSE through
   `pkg-config` (`fuse.pc`, installed under `/usr/local/lib/pkgconfig`).
   On Linux the same crate uses its pure-Rust mount implementation, so only
   `fusermount3` and `/dev/fuse` are required at runtime.

4. Verify:

   ```sh
   dialupfs profiles
   mkdir -p ~/dialup-source ~/dialup-mount
   dialupfs mount ~/dialup-source ~/dialup-mount --modem v90
   ```

   In another terminal:

   ```sh
   dialupfs status ~/dialup-mount
   ls -la ~/dialup-mount
   dialupfs hangup ~/dialup-mount
   dialupfs reconnect ~/dialup-mount
   dialupfs unmount ~/dialup-mount
   ```

Audio playback uses `afplay`, which is included with macOS. It is disabled
unless `--sound` is passed.

## Linux

Install `fusermount3` and make sure `/dev/fuse` is available. The Linux build uses fuser's pure-Rust mount implementation, so libfuse headers are not required:

```sh
# Debian / Ubuntu
sudo apt-get update
sudo apt-get install -y fuse3 pkg-config build-essential

# Fedora
sudo dnf install -y fuse3 pkgconf-pkg-config gcc

# Arch
sudo pacman -S --needed fuse3 pkgconf base-devel
```

Your user must be allowed to mount FUSE filesystems. On Debian/Ubuntu this
usually means membership in the `fuse` group:

```sh
sudo usermod -a -G fuse "$USER"
```

Then build:

```sh
cargo install --path .
```

Audio playback uses `aplay` from ALSA when available; it is optional and
silently skipped if no player exists.

## Build-only environment

If you want to compile and run the simulated tests on a machine without
macFUSE, you can extract the macFUSE SDK without installing the kernel
extension:

```sh
hdiutil attach macfuse-<version>.dmg
pkgutil --expand-full "/Volumes/macFUSE/Extras/macFUSE <version>.pkg" /tmp/macfuse-pkg
mkdir -p /tmp/macfuse-sdk
cp -R "/tmp/macfuse-pkg/Core.pkg/Payload/usr/local/include" /tmp/macfuse-sdk/
cp -R "/tmp/macfuse-pkg/Core.pkg/Payload/usr/local/lib" /tmp/macfuse-sdk/
hdiutil detach /Volumes/macFUSE
PKG_CONFIG_PATH=/tmp/macfuse-sdk/lib/pkgconfig cargo test
```

On macOS the test binary links libfuse even when no mount tests run, and the
loader must also find the macFUSE framework. CI does this by copying the full
package payload into place before running tests. On Linux the test binary uses
the pure-Rust mount implementation and has no libfuse runtime dependency.

## Verifying the installation

```sh
dialupfs profiles
dialupfs benchmark --scheduler-only --modem v92 --bytes 48000
dialupfs sound --output /tmp/dialupfs-handshake.wav --modem v90
```

The scheduler benchmark is a deterministic, no-mount test. Real mount tests
are gated and documented in `tests/mount.rs`.