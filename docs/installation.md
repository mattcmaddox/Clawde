# Clawde Installation Guide

Clawde is a Rust reimplementation of the Claude Code CLI. The fastest way
to install it is via the one-liner installers below. They drop the binary
into `~/.local/bin` (or `$XDG_BIN_HOME` when set) and add that directory
to your `PATH` automatically.

---

## System Requirements

| Platform | Architecture | Minimum OS |
|----------|-------------|------------|
| Linux    | x86_64      | glibc 2.36+ (Debian 12+, Ubuntu 22.04+, Raspberry Pi OS Bookworm) |
| Linux    | aarch64     | glibc 2.36+ (Raspberry Pi 4, AWS Graviton, etc.) |

There are no other runtime dependencies. The binary is statically linked where
possible; on Linux it links against the system glibc.

---

## Quick install (recommended)

### Linux

```bash
curl -fsSL https://github.com/mattcmaddox/Clawde/releases/latest/download/install.sh | bash
```

The installer:

1. Detects your architecture.
2. Downloads the matching archive from the latest GitHub release.
3. Extracts `clawde` into `~/.local/bin/` (or `$XDG_BIN_HOME` when set).
4. Appends that directory to your shell config (`.bashrc`, `.zshrc`,
   `.config/fish/config.fish`).

Open a new terminal afterwards (or `source` the modified shell config) so
the updated `PATH` takes effect, then run `clawde --version` to verify.

### Installer flags

| Flag | Effect |
|---|---|
| `--version 0.1.0` | Install a specific version |
| `--binary <path>` | Install from a local file (skip download) |
| `--install-dir <path>` | Override the install directory |
| `--no-modify-path` | Don't touch shell config |
| `--help` | Show usage |

Example: `curl -fsSL https://.../install.sh | bash -s -- --version 0.1.0`

---

## Via npm / bun

If you have Node.js or Bun installed, you can install Clawde as a global
package. The postinstall script automatically downloads the correct pre-built
native binary for your platform from GitHub Releases — no compilation needed.

```bash
# npm
npm install -g clawde

# bun
bun install -g clawde
```

After installation, run `clawde` directly from your terminal.

You can also run Clawde without a permanent install:

```bash
npx clawde          # via npm
bunx clawde         # via bun
```

**Supported platforms via npm:**

| Platform | Architecture |
|----------|-------------|
| Linux    | x86_64, aarch64 |

---

## Upgrading

Once installed, upgrade in place at any time:

```bash
clawde upgrade               # to the latest release
clawde upgrade --version 0.1.0   # pin to a specific version
clawde upgrade --force       # reinstall the same version
```

The upgrade command downloads the matching archive from GitHub, extracts the
new binary, and replaces the running executable atomically. Settings in
`~/.clawde/` are preserved.

---

## Manual install from GitHub Releases

If you'd rather not run an install script, grab archives directly from
[**GitHub Releases**](https://github.com/mattcmaddox/Clawde/releases):

| Archive | Platform |
|---------|----------|
| `clawde-linux-x86_64.tar.gz` | Linux x86_64 |
| `clawde-linux-aarch64.tar.gz` | Linux ARM64 |

Every archive contains the `clawde` binary plus `LICENSE.md` and `NOTICE`.
Extract `clawde` and put it somewhere on your `PATH`. For example on Linux:

```bash
curl -L https://github.com/mattcmaddox/Clawde/releases/latest/download/clawde-linux-x86_64.tar.gz \
  | tar -xz
chmod +x clawde
sudo mv clawde /usr/local/bin/
```

### User-local install without sudo

```bash
mkdir -p ~/.local/bin
mv clawde ~/.local/bin/clawde
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
source ~/.bashrc
```

For Zsh users, substitute `.zshrc` for `.bashrc`.

---

## Verifying the Installation

```bash
clawde --version
```

A successful installation prints the version string, for example:

```
clawde 0.4.0
```

To confirm the binary is the one you installed:

```bash
which clawde
```

---

## Building from Source

Building from source requires the Rust toolchain (1.100 or later). Install
Rust via [rustup](https://rustup.rs/):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

### Clone and Build

```bash
git clone https://github.com/mattcmaddox/Clawde.git
cd Clawde/src-rust

# Debug build (fast to compile, larger binary, extra runtime checks)
cargo build --package clawde-cli

# Release build (optimised, smaller, suitable for everyday use)
cargo build --release --package clawde-cli
```

The release binary is placed at:

```
src-rust/target/release/clawde
```

Copy it to a directory on your `PATH` as described above.

### Linux system dependencies

On Linux, the build requires ALSA headers (for the optional voice feature),
a C/C++ toolchain, CMake, Ninja, Go, and libclang (BoringSSL builds from
source). On Debian / Ubuntu the release build installs:

```bash
# Debian / Ubuntu
sudo apt-get install -y libasound2-dev pkg-config cmake golang-go ninja-build libclang-dev

# Fedora / RHEL
sudo dnf install -y alsa-lib-devel pkgconf-pkg-config cmake golang ninja-build clang-devel

# Arch
sudo pacman -S alsa-lib pkgconf cmake go ninja clang
```

### Optional cargo features

| Feature | Crate(s) | Description |
|---------|----------|-------------|
| `voice` | `clawde-cli` (default), `clawde-tui`, `clawde-core` | Microphone input / voice prompting. On by default; drop it with `--no-default-features` where the ALSA headers are unavailable. |
| `token_budget` | `clawde-tui` | Token-budget accounting in the TUI. |
| `computer-use` | `clawde-tools` | Screenshot capture and mouse/keyboard control; gates `ComputerUseTool` and its `enigo`/`xcap`/`image` dependencies. |
| `dev_full` | `clawde-cli`, `clawde-tui`, `clawde-core` | Every gated feature reachable from the binary, `voice` included. |

To enable a feature:

```bash
# `voice` is on by default; this builds it explicitly
cargo build --release --package clawde-cli --features voice

# every gated feature reachable from the binary
cargo build --release --package clawde-cli --features dev_full

# `computer-use` lives on clawde-tools and is not forwarded by clawde-cli,
# so it is enabled at the crate that declares it
cargo build --package clawde-tools --features computer-use
```

`dev_full` is forwarded from `clawde-cli` down through `clawde-tui` to
`clawde-core`; a feature name that exists only on a dependency crate is
rejected by cargo ("does not contain this feature"), so each crate in the chain
declares its own passthrough. `scripts/audits/feature-gate-scan.py` fails CI
when a declared feature gates no code.

### Cross-compiling for Linux aarch64

Use `scripts/build.sh`, the single source of truth for building and
releasing clawde (see `docs/build-release-refactor-spec.md`). Both Linux
legs build inside the pinned Docker image `rust:1.100.0-bookworm`, which
carries the cross toolchain and installs the required packages itself:

```bash
# build the ARM64 Linux leg (Docker must be running)
scripts/build.sh build-one linux-aarch64

# build every leg this machine can, or package + publish a release
scripts/build.sh build-all
scripts/build.sh release --version vX.Y.Z --dry-run
```

---

## Shell Completions

Clawde does not currently ship a dedicated `completions` subcommand. All
flags can be discovered via `clawde --help`. If you want basic tab completion
in bash or zsh you can use the generic completion helper built into your shell:

```bash
# bash — add to ~/.bashrc
complete -C clawde clawde

# zsh — add to ~/.zshrc (requires compinit)
compdef _gnu_generic clawde
```

Richer completion scripts may be added in a future release.

---

## Upgrading a source install

```bash
git pull
cd src-rust
cargo build --release --package clawde-cli
```

Then copy `target/release/clawde` to a directory on your `PATH`.

For binary installs (the recommended path), use `clawde upgrade` — see
the [Upgrading](#upgrading) section above.

---

## Uninstalling

If you used the install script, remove the binary it installed (default
`~/.local/bin`, or your `--install-dir`):

```bash
rm ~/.local/bin/clawde
```

For manual installs:

```bash
sudo rm /usr/local/bin/clawde           # if installed system-wide
rm ~/.local/bin/clawde                  # if installed user-local
```

To also remove all settings and session data:

```bash
rm -rf ~/.clawde
```

You may also want to remove the `# clawde` PATH line that the installer
appended to your shell config (`.bashrc`, `.zshrc`, etc.).
