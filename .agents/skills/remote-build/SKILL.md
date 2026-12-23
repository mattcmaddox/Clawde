# Remote Builds on a LAN Build Host

Use a dedicated LAN build host for heavy Rust work (release legs,
cross-compiles, container image builds). Keep the dev/server machine for I/O
work such as version stamping, committing, copying artifacts, packaging, and
publishing.

Substitute your own LAN host alias wherever this page uses `$BUILD_HOST` (for
example `ssh -o BatchMode=yes "$BUILD_HOST" ...`). Do not hard-code private
host names, addresses, or SSH config details in this repository.

## Ground rules

- Release artifacts must be built inside the pinned container image
  `rust:1.100.0-bookworm` through `scripts/build.sh`; the container pins the
  glibc 2.36 floor so binaries run on Debian 12, Ubuntu 22.04, and Raspberry
  Pi OS Bookworm. Never ship a bare-metal build from a newer host.
- Check the image toolchain before compiling. `scripts/build.sh` verifies the
  image's `rustc` against `RUSTC_PIN` (1.100.0) and fails with rebuild
  instructions if it is stale.
- If the host has a prebaked image (`clawde-build:latest`), pass
  `LINUX_BUILD_IMAGE=clawde-build:latest`; otherwise the stock image installs
  its own build packages.
- Build in the background under `nohup` with a log file, then poll the log.
  Do not hold a foreground SSH session open for a long build.

## Build and fetch a leg

```bash
# sync the checkout on the build host (public repo, HTTPS)
ssh -o BatchMode=yes "$BUILD_HOST" \
  'test -d ~/clawde/.git || git clone https://github.com/mattcmaddox/Clawde.git ~/clawde'
ssh -o BatchMode=yes "$BUILD_HOST" \
  'cd ~/clawde && git fetch origin && git checkout -B main origin/main && git log --oneline -1'

# start one release leg
ssh -o BatchMode=yes "$BUILD_HOST" \
  'cd ~/clawde && LINUX_BUILD_IMAGE=clawde-build:latest nohup scripts/build.sh build-one linux-aarch64 > /tmp/build.log 2>&1 & echo started'

# poll
ssh -o BatchMode=yes "$BUILD_HOST" 'tail -5 /tmp/build.log'
```

Copy the result into the local checkout's target path before packaging:

```bash
mkdir -p src-rust/target/aarch64-unknown-linux-gnu/release
scp "$BUILD_HOST":~/clawde/src-rust/target/aarch64-unknown-linux-gnu/release/clawde \
  src-rust/target/aarch64-unknown-linux-gnu/release/clawde
```

Then package and publish locally with `scripts/build.sh package` and
`scripts/build.sh release --version vX.Y.Z --publish-only`.

## Bare-metal checks

Bare-metal builds on the build host are fine for quick compile checks only.
Export the rustup toolchain onto `PATH` in non-interactive shells
(`export PATH="$HOME/.cargo/bin:$PATH"`), and remember that binaries built
against the host's glibc are not release artifacts.

## Toolchain and network notes

- The build host must run Docker for the container legs. Use
  `scripts/build.sh targets` to confirm Docker is reachable.
- Ollama, when used on the LAN, runs on the build host's non-loopback address
  at port 11434. Never substitute `127.0.0.1`; core's online resolver rejects
  loopback anyway.
- If `ssh` asks for a password, key authentication is broken. Ask the user to
  fix it from their own terminal; never enter a password in a command.
