// upgrade.rs — `clawde upgrade` subcommand.
//
// Downloads the latest release from GitHub, extracts it, and atomically
// replaces the running binary.  Mirrors the logic in install.sh / install.ps1
// so that an `upgrade` from inside Clawde feels identical to a fresh install.
//
// Extraction shells out to `tar` (Linux/macOS) or PowerShell `Expand-Archive`
// (Windows) — both are present on every modern system and saves us pulling
// `flate2`/`tar`/`zip` into the cli crate just for one command.

use anyhow::{anyhow, bail, Context, Result};
use clawde_core::github::GITHUB_REPO;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const APP: &str = "clawde";

/// Ed25519 public keys (lowercase hex) trusted to sign a release's SHA256SUMS
/// manifest. Keep old keys here until every supported release has moved to a
/// newer key so a compromised key can be rotated without breaking older
/// clients.
const RELEASE_SIGNING_PUBLIC_KEYS: &[&str] =
    &["49f021901e8ea7f22ca43e2615767d02b896e49c1e482271d5d7f232ec0f3e88"];

pub async fn run_upgrade(args: &[String]) -> Result<()> {
    // -------- arg parsing --------
    let mut requested_version: Option<String> = None;
    let mut force = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-v" | "--version" => {
                requested_version = iter.next().cloned();
                if requested_version.is_none() {
                    bail!("--version requires an argument");
                }
            }
            "--force" | "-f" => force = true,
            unknown => bail!("Unknown option: {}", unknown),
        }
    }

    let current_version = env!("CARGO_PKG_VERSION").to_string();
    println!("Current version: {}", current_version);

    // -------- detect target --------
    let target = detect_target()?;
    println!("Detected target: {}", target);

    // -------- resolve target version --------
    let target_version = if let Some(v) = requested_version {
        v.trim_start_matches('v').to_string()
    } else {
        fetch_latest_version().await?
    };
    println!("Target version:  {}", target_version);

    if target_version == current_version && !force {
        println!("\nAlready running v{} — nothing to do.", current_version);
        println!("Use --force to reinstall the same version, or --version <v> to install a specific one.");
        return Ok(());
    }

    // -------- locate current exe --------
    let exe_path =
        std::env::current_exe().context("could not determine current executable path")?;
    let exe_path = std::fs::canonicalize(&exe_path).unwrap_or(exe_path);
    println!("Installed at:    {}", exe_path.display());

    // -------- download --------
    let (archive_name, is_zip) = archive_name_for_target(&target);
    let url = format!(
        "https://github.com/{}/releases/download/v{}/{}",
        GITHUB_REPO, target_version, archive_name
    );

    let tmp_dir = tempdir_for_upgrade()?;
    let archive_path = tmp_dir.join(&archive_name);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("clawde-upgrade/{}", env!("CARGO_PKG_VERSION")))
        .build()?;

    // -------- verify archive checksum --------
    // The release publishes SHA256SUMS next to the archive; refuse to install
    // a binary whose digest is missing or does not match.
    let sums_url = format!(
        "https://github.com/{}/releases/download/v{}/SHA256SUMS",
        GITHUB_REPO, target_version
    );
    println!("\nFetching checksums from {}", sums_url);
    let sums_bytes = download_bytes(&client, &sums_url).await.context(
        "This update could not be verified: could not fetch SHA256SUMS. Nothing was changed.",
    )?;

    let sig_url = format!(
        "https://github.com/{}/releases/download/v{}/SHA256SUMS.sig",
        GITHUB_REPO, target_version
    );
    println!("Fetching release signature from {}", sig_url);
    let sig_bytes = download_bytes(&client, &sig_url).await.context(
        "This update could not be verified: could not fetch SHA256SUMS.sig. Nothing was changed.",
    )?;
    verify_release_signature(&sums_bytes, &sig_bytes)
        .context("This update could not be verified. Nothing was changed.")?;
    println!("Release signature verified.");

    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let expected_sha = parse_sha256sums(&sums_text, &archive_name).ok_or_else(|| {
        anyhow!(
            "This update could not be verified: SHA256SUMS for v{} has no entry for {}. Nothing was changed.",
            target_version,
            archive_name
        )
    })?;

    println!("Downloading {}", url);
    let archive_bytes = download_bytes(&client, &url).await?;
    verify_sha256(&archive_bytes, &expected_sha).with_context(|| {
        format!(
            "This update could not be verified: checksum mismatch for {}. Nothing was changed.",
            archive_name
        )
    })?;
    std::fs::write(&archive_path, &archive_bytes)?;
    println!("Checksum verified.");

    // -------- extract --------
    let extract_dir = tmp_dir.join("extracted");
    std::fs::create_dir_all(&extract_dir)?;
    println!("Extracting…");
    extract_archive(&archive_path, &extract_dir, is_zip)?;

    // -------- locate the new binary --------
    let bin_name = if cfg!(target_os = "windows") {
        "clawde.exe"
    } else {
        "clawde"
    };
    let new_binary = extract_dir.join(bin_name);
    let selected_binary = if new_binary.exists() {
        new_binary.clone()
    } else {
        // Some archives may extract into a subdirectory — search shallowly.
        let mut candidates: Vec<PathBuf> = Vec::new();
        for entry in walkdir_shallow(&extract_dir, 3) {
            if entry.file_name().and_then(|n| n.to_str()) == Some(bin_name) {
                candidates.push(entry);
            }
        }
        if candidates.is_empty() {
            bail!(
                "Archive did not contain expected binary '{}'.\nExtracted to: {}",
                bin_name,
                extract_dir.display()
            );
        }
        candidates.remove(0)
    };
    // Never install a symlink or a path that escapes the extraction root,
    // even when the archive listing looked clean.
    let extract_root =
        std::fs::canonicalize(&extract_dir).context("could not resolve extraction directory")?;
    if std::fs::symlink_metadata(&selected_binary)?
        .file_type()
        .is_symlink()
    {
        bail!(
            "Downloaded binary '{}' is a symlink — refusing to install",
            selected_binary.display()
        );
    }
    let resolved_binary = std::fs::canonicalize(&selected_binary)
        .with_context(|| format!("could not resolve {}", selected_binary.display()))?;
    if !resolved_binary.starts_with(&extract_root) {
        bail!(
            "Downloaded binary '{}' resolves outside the extraction directory",
            selected_binary.display()
        );
    }
    if selected_binary != new_binary {
        std::fs::copy(&selected_binary, &new_binary)?;
    }

    // -------- swap --------
    println!("Replacing running binary…");
    swap_binary(&exe_path, &new_binary)?;

    // -------- macOS quarantine strip --------
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&exe_path)
            .status();
    }

    // -------- cleanup --------
    let _ = std::fs::remove_dir_all(&tmp_dir);

    println!("\nUpgraded to v{}.", target_version);
    println!("Run `clawde --version` in a new shell to verify.");
    Ok(())
}

fn print_help() {
    println!(
        "Usage: clawde upgrade [options]\n\n\
         Alias: clawde update\n\n\
         Options:\n\
           -v, --version <v>   Install a specific version (default: latest)\n\
           -f, --force         Reinstall even if already up to date\n\
           -h, --help          Show this help\n\n\
         Downloads the latest clawde release from GitHub and replaces this\n\
         binary in place. Your settings and sessions are preserved."
    );
}

// ---------------------------------------------------------------------------
// Target detection
// ---------------------------------------------------------------------------

fn detect_target() -> Result<String> {
    let os = if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        bail!("Unsupported OS for upgrade");
    };

    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        bail!("Unsupported architecture for upgrade");
    };

    Ok(format!("{}-{}", os, arch))
}

fn archive_name_for_target(target: &str) -> (String, bool) {
    if target.starts_with("windows") {
        (format!("{}-{}.zip", APP, target), true)
    } else {
        (format!("{}-{}.tar.gz", APP, target), false)
    }
}

// ---------------------------------------------------------------------------
// GitHub API: latest version
// ---------------------------------------------------------------------------

async fn fetch_latest_version() -> Result<String> {
    let url = format!(
        "{}/repos/{}/releases/latest",
        clawde_core::github::GITHUB_API_BASE,
        GITHUB_REPO
    );
    let client = clawde_core::github::api_client();
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        bail!("GitHub API returned {} for {}", resp.status(), url);
    }
    let json: serde_json::Value = resp.json().await?;
    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("no tag_name in GitHub API response"))?;
    Ok(tag.trim_start_matches('v').to_string())
}

// ---------------------------------------------------------------------------
// Download and checksum verification
// ---------------------------------------------------------------------------

async fn download_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        bail!(
            "Download failed: HTTP {} for {}\n\
             Check that this version exists in the releases page.",
            resp.status(),
            url
        );
    }
    Ok(resp.bytes().await?.to_vec())
}

/// Find the SHA-256 digest for `file_name` in a `sha256sum`-format manifest
/// (`<64-hex>  <filename>`, with an optional `*` binary marker or `./` prefix).
fn parse_sha256sums(contents: &str, file_name: &str) -> Option<String> {
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let name = name.trim_start_matches('*').trim_start_matches("./");
        if name == file_name
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Verify the detached Ed25519 signature on the release SHA256SUMS manifest.
fn verify_release_signature(manifest: &[u8], signature: &[u8]) -> Result<()> {
    verify_manifest_signature(manifest, signature, RELEASE_SIGNING_PUBLIC_KEYS)
}

fn verify_manifest_signature(
    manifest: &[u8],
    signature: &[u8],
    public_keys: &[&str],
) -> Result<()> {
    if signature.is_empty() {
        bail!("release manifest signature is missing");
    }
    if signature.len() != 64 {
        bail!(
            "release manifest signature is malformed (expected 64 bytes, got {})",
            signature.len()
        );
    }
    for key in public_keys {
        let key = key.trim();
        let key_bytes = hex::decode(key)
            .with_context(|| format!("trusted release key {key} is not valid hex"))?;
        let raw_key: [u8; 32] = key_bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("trusted release key {key} must be 32 bytes"))?;
        let verifier = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, raw_key);
        if verifier.verify(manifest, signature).is_ok() {
            return Ok(());
        }
    }
    bail!("release manifest signature does not match any trusted release key")
}

fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let actual = hex::encode(Sha256::digest(bytes));
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        bail!("expected SHA-256 {}, got {}", expected_hex.trim(), actual)
    }
}

/// Reject archive member names that would escape the extraction directory or
/// name an absolute path.
fn validate_archive_entries(listing: &str) -> Result<()> {
    for raw in listing.lines() {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.starts_with('/')
            || entry.starts_with('\\')
            || entry.as_bytes().get(1) == Some(&b':')
        {
            bail!("Archive contains an absolute path: {}", entry);
        }
        if entry.split(['/', '\\']).any(|part| part == "..") {
            bail!("Archive contains a parent-directory path: {}", entry);
        }
    }
    Ok(())
}

/// Reject symlinks, hard links, sockets, devices and FIFOs reported by `tar -tv`.
fn validate_archive_link_entries(details: &str) -> Result<()> {
    for line in details.lines() {
        let first = line.trim_start().chars().next();
        if matches!(first, Some('l' | 'h' | 'c' | 'b' | 'p' | 's')) {
            bail!(
                "Archive contains a non-regular entry (link/socket/device/fifo): {}",
                line.trim()
            );
        }
    }
    Ok(())
}

/// List zip entries on Windows with PowerShell so the Windows upgrade path does
/// not require `tar` (bsdtar is not present on every Windows install).
#[cfg(target_os = "windows")]
fn validate_zip_with_powershell(archive: &Path) -> Result<()> {
    let path = archive.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.IO.Compression.FileSystem; \
         $zip = [System.IO.Compression.ZipFile]::OpenRead('{path}'); \
         try {{ foreach ($e in $zip.Entries) {{ \
             $mode = ($e.ExternalAttributes -shr 16) -band 0xF000; \
             if ($mode -eq 0xA000) {{ throw \"Archive contains a symlink entry: $($e.FullName)\" }}; \
             Write-Output $e.FullName \
         }} }} finally {{ $zip.Dispose() }}"
    );
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .context("failed to run PowerShell to list zip entries")?;
    if !output.status.success() {
        bail!(
            "PowerShell failed to inspect zip entries: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    validate_archive_entries(&String::from_utf8_lossy(&output.stdout))
}

fn validate_archive_listing(archive: &Path, is_zip: bool) -> Result<()> {
    if is_zip && cfg!(target_os = "windows") {
        #[cfg(target_os = "windows")]
        if let Ok(()) = validate_zip_with_powershell(archive) {
            return Ok(());
        }
        // Fall through to tar when PowerShell is unavailable.
    }

    let list_arg = if is_zip { "-tf" } else { "-tzf" };
    let listing = std::process::Command::new("tar")
        .args([list_arg, &archive.to_string_lossy()])
        .output()
        .context("failed to run tar to list archive entries")?;
    if !listing.status.success() {
        bail!(
            "tar failed to list archive entries: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        );
    }
    validate_archive_entries(&String::from_utf8_lossy(&listing.stdout))?;

    let detail_arg = if is_zip { "-tvf" } else { "-tvzf" };
    let details = std::process::Command::new("tar")
        .args([detail_arg, &archive.to_string_lossy()])
        .output()
        .context("failed to run tar to inspect archive entries")?;
    if !details.status.success() {
        bail!(
            "tar failed to inspect archive entries: {}",
            String::from_utf8_lossy(&details.stderr).trim()
        );
    }
    validate_archive_link_entries(&String::from_utf8_lossy(&details.stdout))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Extraction (shells out — tar is on every modern system, including Windows 10+)
// ---------------------------------------------------------------------------

fn extract_archive(archive: &Path, dest: &Path, is_zip: bool) -> Result<()> {
    validate_archive_listing(archive, is_zip)?;
    if is_zip {
        // Windows: prefer PowerShell Expand-Archive; fall back to tar -xf.
        let ps_status = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
                    archive.display(),
                    dest.display()
                ),
            ])
            .status();
        if let Ok(s) = ps_status {
            if s.success() {
                return Ok(());
            }
        }
        // tar -xf works on Windows 10+ via bsdtar.
        let status = std::process::Command::new("tar")
            .args([
                "-xf",
                &archive.to_string_lossy(),
                "-C",
                &dest.to_string_lossy(),
            ])
            .status()
            .context("failed to spawn tar")?;
        if !status.success() {
            bail!("tar -xf returned non-zero exit status: {}", status);
        }
        Ok(())
    } else {
        let status = std::process::Command::new("tar")
            .args([
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &dest.to_string_lossy(),
            ])
            .status()
            .context("failed to spawn tar")?;
        if !status.success() {
            bail!("tar -xzf returned non-zero exit status: {}", status);
        }
        Ok(())
    }
}

// Shallow walker (avoids pulling walkdir crate just for this).
fn walkdir_shallow(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    fn rec(dir: &Path, depth_left: usize, out: &mut Vec<PathBuf>) {
        if depth_left == 0 {
            return;
        }
        let read = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                rec(&path, depth_left - 1, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    rec(root, max_depth, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Atomic binary swap
// ---------------------------------------------------------------------------

pub(crate) fn swap_binary(current: &Path, new: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        // Windows holds an exclusive lock on the running .exe — we can rename
        // it but not unlink it, so move-aside, then move-in-place.
        let mut sidelined = current.to_path_buf();
        sidelined.set_extension("exe.old");
        let _ = std::fs::remove_file(&sidelined);
        std::fs::rename(current, &sidelined).with_context(|| {
            format!("failed to sideline current exe to {}", sidelined.display())
        })?;
        if let Err(e) = std::fs::copy(new, current) {
            // Try to roll back the rename so the user isn't left without clawde.
            let _ = std::fs::rename(&sidelined, current);
            bail!("failed to install new binary: {}", e);
        }
        // Best-effort cleanup of the old exe (Windows may keep it locked
        // until the running process exits — that's fine).
        let _ = std::fs::remove_file(&sidelined);
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        // Renaming over an executing file is allowed (it just replaces the
        // directory entry; the old inode lives until the process exits), but
        // opening it for writing is not — copy-on-write fails with ETXTBSY
        // ("Text file busy"). So: copy the new binary to a temp file in the
        // same directory, then rename it into place atomically.
        let tmp = current.with_extension(format!("clawde-new-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::fs::copy(new, &tmp)
            .with_context(|| format!("failed to copy new binary into {}", tmp.display()))?;
        let _ = std::process::Command::new("chmod")
            .arg("755")
            .arg(&tmp)
            .status();
        if let Err(e) = std::fs::rename(&tmp, current) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| {
                format!("failed to replace {} with new binary", current.display())
            });
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tempdir
// ---------------------------------------------------------------------------

fn tempdir_for_upgrade() -> Result<PathBuf> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = base.join(format!("clawde-upgrade-{}-{}", pid, now));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn parse_sha256sums_finds_matching_archive_and_ignores_others() {
        let hash = "a".repeat(64);
        let other = "b".repeat(64);
        let manifest =
            format!("{other}  clawde-macos-aarch64.tar.gz\n{hash} *clawde-linux-x86_64.tar.gz\n");
        assert_eq!(
            parse_sha256sums(&manifest, "clawde-linux-x86_64.tar.gz"),
            Some(hash.clone())
        );
        assert_eq!(
            parse_sha256sums(&manifest, "clawde-macos-aarch64.tar.gz"),
            Some(other)
        );
        assert_eq!(parse_sha256sums(&manifest, "missing.tar.gz"), None);
        assert_eq!(
            parse_sha256sums("not-a-hash  file.tar.gz", "file.tar.gz"),
            None
        );
    }

    const TEST_MANIFEST: &[u8] = b"clawde-ed25519-test-manifest";
    const TEST_PUBLIC_KEY: &str =
        "d1fc6a8313d430979871c74cd732a6198efc20cba40599eff90c0779a2caac0e";
    const TEST_SIGNATURE_HEX: &str = "d7fd2cec32f23889c015619b5596002987ac1c24c70d1fad9ea66f1c2f5a385030a12842390bd91139104a0a120b225ace6c0cd11f4554842bf115b3db714305";

    #[test]
    fn release_signature_accepts_a_valid_signature_and_rotates_keys() {
        let signature = hex::decode(TEST_SIGNATURE_HEX).unwrap();
        verify_manifest_signature(TEST_MANIFEST, &signature, &[TEST_PUBLIC_KEY])
            .expect("valid Ed25519 signature must pass");
        let rotated = [RELEASE_SIGNING_PUBLIC_KEYS[0], TEST_PUBLIC_KEY];
        verify_manifest_signature(TEST_MANIFEST, &signature, &rotated)
            .expect("a signature must pass when any trusted key matches");
    }

    #[test]
    fn release_signature_rejects_tampered_manifest_wrong_key_and_missing_signature() {
        let signature = hex::decode(TEST_SIGNATURE_HEX).unwrap();
        assert!(verify_manifest_signature(
            b"clawde-ed25519-test-manifest-tampered",
            &signature,
            &[TEST_PUBLIC_KEY]
        )
        .is_err());
        assert!(verify_manifest_signature(
            TEST_MANIFEST,
            &signature,
            &[RELEASE_SIGNING_PUBLIC_KEYS[0]]
        )
        .is_err());
        assert!(verify_manifest_signature(TEST_MANIFEST, &[], &[TEST_PUBLIC_KEY]).is_err());
        assert!(
            verify_manifest_signature(TEST_MANIFEST, &signature[..63], &[TEST_PUBLIC_KEY]).is_err()
        );
    }

    #[test]
    fn embedded_release_signing_keys_are_valid_ed25519_public_keys() {
        assert!(!RELEASE_SIGNING_PUBLIC_KEYS.is_empty());
        for key in RELEASE_SIGNING_PUBLIC_KEYS {
            let decoded = hex::decode(key).expect("embedded key must be hex");
            assert_eq!(decoded.len(), 32, "embedded key must be 32 bytes");
        }
    }

    #[test]
    fn verify_sha256_accepts_a_match_and_rejects_a_mismatch() {
        let bytes = b"clawde release archive";
        let digest = hex::encode(Sha256::digest(bytes));
        verify_sha256(bytes, &digest).expect("matching digest must pass");
        verify_sha256(bytes, &digest.to_ascii_uppercase()).expect("case must not matter");
        assert!(verify_sha256(bytes, &"0".repeat(64)).is_err());
    }

    #[test]
    fn archive_listing_rejects_traversal_and_absolute_paths() {
        validate_archive_entries("clawde\nREADME.md").expect("plain names are safe");
        validate_archive_entries("./clawde\nsub/dir/file").expect("relative paths are safe");
        assert!(validate_archive_entries("../evil\nclawde").is_err());
        assert!(validate_archive_entries("sub/../../evil").is_err());
        assert!(validate_archive_entries("/etc/passwd").is_err());
        assert!(validate_archive_entries("C:\\evil").is_err());
        assert!(validate_archive_entries("..\\evil").is_err());
        assert!(validate_archive_link_entries(
            "lrwxrwxrwx user user 7 Jan 1 00:00 clawde -> /bin/sh"
        )
        .is_err());
        assert!(validate_archive_link_entries("hrw-r--r-- user user 7 Jan 1 00:00 hard").is_err());
        assert!(validate_archive_link_entries("srwxr-xr-x user user 0 Jan 1 00:00 sock").is_err());
        validate_archive_link_entries("-rwxr-xr-x user user 7 Jan 1 00:00 clawde").unwrap();
    }

    #[test]
    fn swap_binary_replaces_target() {
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = std::env::temp_dir().join(format!(
            "clawde-swap-test-{}-{}",
            std::process::id(),
            unique
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let current = tmp.join("clawde");
        let new = tmp.join("new-clawde");
        std::fs::write(&current, b"old binary").unwrap();
        std::fs::write(&new, b"new binary").unwrap();

        swap_binary(&current, &new).unwrap();

        assert_eq!(std::fs::read(&current).unwrap(), b"new binary");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
