//! Self-update engine for `meh update` / `meh upgrade` and TUI `/update` / `/upgrade`.
//!
//! Security invariants:
//! - Release metadata and archives are fetched over HTTPS from the official repository only.
//! - Prebuilt archives MUST match a SHA-256 digest from the release's `SHA256SUMS` asset.
//! - Extracted binaries are verified to be regular files (never symlinks) and must pass
//!   `<bin> --version` before atomically replacing the destination executable.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const REPO: &str = "Slaviaaa2/MeowHarness";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// `CURRENT_VERSION` plus the git commit, e.g. `0.2.0 (6f2a953)`.
pub const CURRENT_BUILD: &str = env!("MEH_VERSION");
const GITHUB_API_BASE: &str = "https://api.github.com";

/// CLI flags for `meh update` (visible alias: `meh upgrade`).
#[derive(Debug, Clone, clap::Args)]
pub struct UpdateArgs {
    /// Check whether a newer release is available without modifying the binary
    #[arg(long)]
    pub check: bool,
    /// Update to the rolling `nightly` build from `main`
    #[arg(long, conflicts_with = "version")]
    pub nightly: bool,
    /// Install a specific release tag (e.g. `v0.1.0` or `nightly`)
    #[arg(long, value_name = "TAG")]
    pub version: Option<String>,
    /// Build and install from source via `cargo install --git ...`
    #[arg(long)]
    pub from_source: bool,
    /// Also check/update the standard RustXNG search binary
    #[arg(long)]
    pub with_rustxng: bool,
    /// Install directory override (default: directory of current `meh` binary, or ~/.local/bin)
    #[arg(long)]
    pub prefix: Option<PathBuf>,
    /// Skip interactive confirmation prompt
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Print update check/result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum UpdateChannel {
    LatestStable,
    Nightly,
    Tag(String),
}

impl UpdateChannel {
    pub fn label(&self) -> String {
        match self {
            Self::LatestStable => "latest stable".into(),
            Self::Nightly => "nightly".into(),
            Self::Tag(tag) => tag.clone(),
        }
    }

    pub fn normalized_tag(&self) -> Option<String> {
        match self {
            Self::LatestStable => None,
            Self::Nightly => Some("nightly".into()),
            Self::Tag(raw) => {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("nightly") {
                    Some("nightly".into())
                } else if trimmed.starts_with('v') {
                    Some(trimmed.to_string())
                } else {
                    Some(format!("v{trimmed}"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckReport {
    pub current_version: String,
    pub channel: String,
    pub target_tag: Option<String>,
    pub release_name: Option<String>,
    pub published_at: Option<String>,
    pub release_url: Option<String>,
    pub update_available: bool,
    pub asset_available: bool,
    pub target_triple: Option<String>,
    pub install_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateApplyReport {
    pub previous_version: String,
    pub installed_version: String,
    pub target_tag: String,
    pub method: String,
    pub install_path: PathBuf,
    pub rustxng_status: Option<String>,
}

/// Platform target triple + archive extension matching `.github/workflows/{release,nightly}.yml`.
pub fn current_target_asset() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(("x86_64-unknown-linux-gnu", "tar.gz")),
        ("linux", "aarch64") => Some(("aarch64-unknown-linux-gnu", "tar.gz")),
        ("macos", "x86_64") => Some(("x86_64-apple-darwin", "tar.gz")),
        ("macos", "aarch64") => Some(("aarch64-apple-darwin", "tar.gz")),
        ("windows", "x86_64") => Some(("x86_64-pc-windows-msvc", "zip")),
        _ => None,
    }
}

/// Parse a `vX.Y.Z` or `X.Y.Z` semver string into `(major, minor, patch)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let without_name = trimmed.strip_prefix("meh ").unwrap_or(trimmed).trim();
    let clean = without_name.strip_prefix('v').unwrap_or(without_name);
    let base = clean.split(['-', '+']).next()?;
    let mut parts = base.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `candidate_tag` is newer than `current_version` (nightly always returns `true`).
pub fn is_newer_release(
    current_version: &str,
    candidate_tag: &str,
    channel: &UpdateChannel,
) -> bool {
    if matches!(channel, UpdateChannel::Nightly)
        || candidate_tag.trim().eq_ignore_ascii_case("nightly")
    {
        return true;
    }
    match (parse_semver(current_version), parse_semver(candidate_tag)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => {
            candidate_tag.trim().trim_start_matches('v')
                != current_version.trim().trim_start_matches('v')
        }
    }
}

/// Reject untrusted redirect/download URLs (only official GitHub release hosts over HTTPS).
pub fn verify_download_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).context("invalid release download URL")?;
    if parsed.scheme() != "https" {
        bail!("refusing non-HTTPS update URL: {url}");
    }
    let host = parsed
        .host_str()
        .context("update URL is missing a host")?
        .to_ascii_lowercase();
    let trusted_host = host == "github.com"
        || host == "api.github.com"
        || host == "objects.githubusercontent.com"
        || host == "release-assets.githubusercontent.com"
        || host.ends_with(".githubusercontent.com");
    if !trusted_host {
        bail!("refusing untrusted update download host '{host}'");
    }
    if host == "github.com" && !parsed.path().starts_with(&format!("/{REPO}/")) {
        bail!("refusing download URL outside repository '{REPO}'");
    }
    Ok(())
}

/// Parse a `SHA256SUMS` file and extract the expected lowercase hex digest for `asset_name`.
pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        let file_base = file.rsplit('/').next().unwrap_or(file);
        if (file == asset_name || file_base == asset_name)
            && hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Verify that `bytes` matches `expected_hex` (64-char SHA-256 hex digest).
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let actual: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        bail!("SHA-256 mismatch: expected {expected}, got {actual}");
    }
    Ok(())
}

/// Resolve the destination `meh` executable path to update.
pub fn resolve_install_path(prefix: Option<&Path>) -> PathBuf {
    let exe_name = if cfg!(windows) { "meh.exe" } else { "meh" };
    if let Some(dir) = prefix {
        return dir.join(exe_name);
    }
    let preferred = meh_protocol::integrations::preferred_meh_binary();
    let preferred_str = preferred.to_string_lossy();
    let is_build_dir = preferred_str.contains("/target/debug/")
        || preferred_str.contains("/target/release/")
        || preferred_str.contains("\\target\\debug\\")
        || preferred_str.contains("\\target\\release\\");
    if !is_build_dir && preferred.is_absolute() {
        return preferred;
    }
    default_install_dir().join(exe_name)
}

fn default_install_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MEH_INSTALL_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| PathBuf::from(h).join(".local").join("bin"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("meh/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to initialize HTTP client for self-update")
}

fn release_api_url(api_base: &str, channel: &UpdateChannel) -> String {
    let base = api_base.trim_end_matches('/');
    match channel.normalized_tag() {
        None => format!("{base}/repos/{REPO}/releases/latest"),
        Some(tag) => format!("{base}/repos/{REPO}/releases/tags/{tag}"),
    }
}

fn fetch_release(
    client: &reqwest::blocking::Client,
    api_base: &str,
    channel: &UpdateChannel,
) -> Result<GitHubRelease> {
    let url = release_api_url(api_base, channel);
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .with_context(|| format!("failed to contact GitHub Releases API ({url})"))?;
    if !resp.status().is_success() {
        bail!(
            "GitHub Releases API returned HTTP {} for {}",
            resp.status().as_u16(),
            channel.label()
        );
    }
    resp.json::<GitHubRelease>()
        .context("failed to parse GitHub release metadata")
}

fn expected_asset_name() -> Option<(String, &'static str)> {
    let (triple, ext) = current_target_asset()?;
    Some((format!("meh-{triple}.{ext}"), triple))
}

fn build_check_report(
    release: &GitHubRelease,
    channel: &UpdateChannel,
    install_path: PathBuf,
) -> UpdateCheckReport {
    let expected = expected_asset_name();
    let asset_available = expected
        .as_ref()
        .is_some_and(|(name, _)| release.assets.iter().any(|a| a.name == *name));
    let update_available = is_newer_release(CURRENT_VERSION, &release.tag_name, channel);
    UpdateCheckReport {
        current_version: CURRENT_VERSION.to_string(),
        channel: channel.label(),
        target_tag: Some(release.tag_name.clone()),
        release_name: release.name.clone(),
        published_at: release.published_at.clone(),
        release_url: release.html_url.clone(),
        update_available,
        asset_available,
        target_triple: expected.map(|(_, triple)| triple.to_string()),
        install_path,
    }
}

/// Extract `meh` from a verified archive into `extract_dir` and return its path.
fn extract_binary(archive_path: &Path, ext: &str, extract_dir: &Path) -> Result<PathBuf> {
    let exe_name = if cfg!(windows) { "meh.exe" } else { "meh" };
    if ext == "tar.gz" {
        let mut cmd = Command::new("tar");
        cmd.arg("-xzf").arg(archive_path).arg("-C").arg(extract_dir);
        #[cfg(unix)]
        cmd.args(["--no-same-owner", "--no-same-permissions"]);
        let status = cmd
            .status()
            .context("failed to invoke `tar` to extract release archive")?;
        anyhow::ensure!(status.success(), "`tar` extraction failed ({status})");
    } else if ext == "zip" {
        let status = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Expand-Archive",
                "-Path",
                &archive_path.to_string_lossy(),
                "-DestinationPath",
                &extract_dir.to_string_lossy(),
                "-Force",
            ])
            .status()
            .context("failed to invoke PowerShell Expand-Archive")?;
        anyhow::ensure!(status.success(), "zip extraction failed ({status})");
    } else {
        bail!("unsupported archive extension '{ext}'");
    }
    let candidate = extract_dir.join(exe_name);
    let meta = std::fs::symlink_metadata(&candidate).with_context(|| {
        format!(
            "release archive did not contain expected binary '{}'",
            exe_name
        )
    })?;
    if !meta.file_type().is_file() {
        bail!(
            "extracted '{}' is not a regular file (refusing symlink/special file)",
            candidate.display()
        );
    }
    Ok(candidate)
}

/// Atomically install `src_bin` onto `dest_path`, checking `src_bin --version` first.
pub fn install_verified_binary(src_bin: &Path, dest_path: &Path) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    let output = Command::new(src_bin)
        .arg("--version")
        .output()
        .with_context(|| format!("failed to verify downloaded binary {}", src_bin.display()))?;
    if !output.status.success() {
        bail!(
            "downloaded binary failed `--version` check ({})",
            output.status
        );
    }
    let installed_version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if installed_version.is_empty() {
        bail!("downloaded binary produced empty `--version` output");
    }

    let parent = dest_path
        .parent()
        .context("destination binary path has no parent directory")?;
    std::fs::create_dir_all(parent)?;
    let tmp_dest = parent.join(format!(".meh-update-{}.tmp", std::process::id()));
    std::fs::copy(src_bin, &tmp_dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_dest, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    {
        if dest_path.exists() {
            let old = parent.join(format!(".meh-old-{}.exe", std::process::id()));
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(dest_path, &old);
        }
    }
    if let Err(err) = std::fs::rename(&tmp_dest, dest_path) {
        let _ = std::fs::remove_file(&tmp_dest);
        return Err(err)
            .with_context(|| format!("failed to replace executable at {}", dest_path.display()));
    }
    Ok(installed_version)
}

fn build_from_source(channel: &UpdateChannel, dest_path: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("failed to create temp directory for source build")?;
    let mut args = vec![
        "install".to_string(),
        "--git".to_string(),
        format!("https://github.com/{REPO}.git"),
        "meh-cli".to_string(),
        "--locked".to_string(),
        "--root".to_string(),
        tmp.path().to_string_lossy().to_string(),
        "--force".to_string(),
    ];
    match channel {
        UpdateChannel::Nightly => {
            args.push("--branch".into());
            args.push("main".into());
        }
        UpdateChannel::Tag(tag) => {
            let normalized = channel.normalized_tag().unwrap_or_else(|| tag.clone());
            if normalized == "nightly" {
                args.push("--branch".into());
                args.push("main".into());
            } else {
                args.push("--tag".into());
                args.push(normalized);
            }
        }
        UpdateChannel::LatestStable => {}
    }
    let status = Command::new("cargo")
        .args(&args)
        .status()
        .context("failed to run `cargo install` (is Rust/cargo installed?)")?;
    anyhow::ensure!(status.success(), "`cargo install` failed ({status})");
    let exe_name = if cfg!(windows) { "meh.exe" } else { "meh" };
    let built = tmp.path().join("bin").join(exe_name);
    install_verified_binary(&built, dest_path)
}

fn channel_from_flags(nightly: bool, version: Option<&str>) -> UpdateChannel {
    if nightly {
        UpdateChannel::Nightly
    } else if let Some(v) = version {
        if v.trim().eq_ignore_ascii_case("nightly") {
            UpdateChannel::Nightly
        } else {
            UpdateChannel::Tag(v.trim().to_string())
        }
    } else {
        UpdateChannel::LatestStable
    }
}

/// Run `meh update` / `meh upgrade` from the CLI.
pub fn run(args: &UpdateArgs, out: &mut dyn Write) -> Result<()> {
    run_with(args, GITHUB_API_BASE, out, std::io::stdin().is_terminal())
}

fn run_with(
    args: &UpdateArgs,
    api_base: &str,
    out: &mut dyn Write,
    interactive: bool,
) -> Result<()> {
    let channel = channel_from_flags(args.nightly, args.version.as_deref());
    let install_path = resolve_install_path(args.prefix.as_deref());
    let client = http_client()?;

    if args.check {
        let release = fetch_release(&client, api_base, &channel)?;
        let report = build_check_report(&release, &channel, install_path);
        if args.json {
            writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
        } else {
            format_check_report(out, &report)?;
        }
        return Ok(());
    }

    let release = if args.from_source {
        None
    } else {
        match fetch_release(&client, api_base, &channel) {
            Ok(r) => Some(r),
            Err(err) => {
                bail!("{err}. Retry with `meh update --from-source` to build from Git instead.")
            }
        }
    };

    let target_tag = release
        .as_ref()
        .map(|r| r.tag_name.clone())
        .or_else(|| channel.normalized_tag())
        .unwrap_or_else(|| "latest".into());

    if let Some(ref rel) = release {
        let newer = is_newer_release(CURRENT_VERSION, &rel.tag_name, &channel);
        if !newer && matches!(channel, UpdateChannel::LatestStable) && !args.with_rustxng {
            if args.json {
                let report = build_check_report(rel, &channel, install_path);
                writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
            } else {
                writeln!(
                    out,
                    "Already up to date: meh v{CURRENT_VERSION} (latest release: {}).",
                    rel.tag_name
                )?;
                writeln!(
                    out,
                    "Tip: pass `--nightly` for the rolling main build, or `--with-rustxng` to refresh RustXNG."
                )?;
            }
            return Ok(());
        }
    }

    let method = if args.from_source {
        "source build (`cargo install --git`)".to_string()
    } else {
        format!("GitHub Release ({target_tag}, SHA-256 verified)")
    };

    if !args.json {
        writeln!(
            out,
            "Current:  v{CURRENT_BUILD}\nTarget:   {target_tag} ({})\nMethod:   {method}\nLocation: {}",
            channel.label(),
            install_path.display()
        )?;
        if args.with_rustxng {
            writeln!(out, "Extras:   will also update RustXNG search binary")?;
        }
    }

    if !args.yes {
        if !interactive {
            bail!("pass --yes when running `meh update` non-interactively");
        }
        write!(out, "Proceed with update? [y/N] ")?;
        out.flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !line.trim().eq_ignore_ascii_case("y") {
            bail!("update cancelled");
        }
    }

    let installed_version = if args.from_source {
        build_from_source(&channel, &install_path)?
    } else {
        let rel = release.expect("release present when not from_source");
        download_and_install_release(&client, &rel, &install_path, api_base == GITHUB_API_BASE)?
    };

    let rustxng_status = if args.with_rustxng {
        let dir = install_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(default_install_dir);
        let msg =
            meh_orchestrator::web_search::install_rustxng_binary(&dir, true, args.from_source)
                .map_err(|e| anyhow::anyhow!("RustXNG update failed: {e}"))?;
        Some(msg)
    } else {
        None
    };

    let report = UpdateApplyReport {
        previous_version: format!("meh {CURRENT_BUILD}"),
        installed_version,
        target_tag,
        method,
        install_path,
        rustxng_status,
    };
    if args.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    } else {
        writeln!(
            out,
            "✓ Updated {} ({} -> {})",
            report.install_path.display(),
            report.previous_version,
            report.installed_version
        )?;
        if let Some(rx) = &report.rustxng_status {
            writeln!(out, "✓ {rx}")?;
        }
    }
    Ok(())
}

fn download_and_install_release(
    client: &reqwest::blocking::Client,
    release: &GitHubRelease,
    dest_path: &Path,
    enforce_github_host: bool,
) -> Result<String> {
    let (asset_name, ext) = current_target_asset()
        .map(|(triple, ext)| (format!("meh-{triple}.{ext}"), ext))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no prebuilt binary for {}/{}; retry with `--from-source`",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "release '{}' does not contain asset '{asset_name}'; retry with `--from-source`",
                release.tag_name
            )
        })?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| {
            anyhow::anyhow!(
                "release '{}' is missing mandatory `SHA256SUMS` checksum file (refusing unverified download)",
                release.tag_name
            )
        })?;

    if enforce_github_host {
        verify_download_url(&asset.browser_download_url)?;
        verify_download_url(&sums_asset.browser_download_url)?;
    }

    let sums_text = client
        .get(&sums_asset.browser_download_url)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
        .context("failed to download SHA256SUMS")?;
    let expected_sha = parse_sha256_for_asset(&sums_text, &asset_name).ok_or_else(|| {
        anyhow::anyhow!("SHA256SUMS does not list a valid SHA-256 digest for '{asset_name}'")
    })?;

    let archive_bytes = client
        .get(&asset.browser_download_url)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.bytes())
        .with_context(|| format!("failed to download '{asset_name}'"))?;
    verify_sha256(&archive_bytes, &expected_sha)?;

    let tmp = tempfile::tempdir().context("failed to create temp extraction directory")?;
    let archive_path = tmp.path().join(&asset_name);
    std::fs::write(&archive_path, &archive_bytes)?;
    let extract_dir = tmp.path().join("extract");
    std::fs::create_dir_all(&extract_dir)?;
    let extracted_bin = extract_binary(&archive_path, ext, &extract_dir)?;
    install_verified_binary(&extracted_bin, dest_path)
}

fn format_check_report(out: &mut dyn Write, report: &UpdateCheckReport) -> Result<()> {
    writeln!(out, "Current version: v{}", report.current_version)?;
    writeln!(out, "Channel:         {}", report.channel)?;
    if let Some(tag) = &report.target_tag {
        let pub_note = report
            .published_at
            .as_deref()
            .map(|d| format!(" (published {d})"))
            .unwrap_or_default();
        writeln!(out, "Latest release:  {tag}{pub_note}")?;
    }
    if let Some(url) = &report.release_url {
        writeln!(out, "Release URL:     {url}")?;
    }
    writeln!(out, "Install path:    {}", report.install_path.display())?;
    if report.update_available {
        writeln!(
            out,
            "Status:          Update available (prebuilt asset: {})",
            if report.asset_available {
                "yes"
            } else {
                "no — use --from-source"
            }
        )?;
        let cmd = if report.channel == "nightly" {
            "meh update --nightly"
        } else {
            "meh update"
        };
        writeln!(
            out,
            "Next step:       Run `{cmd}` (or `/update apply` in TUI)."
        )?;
    } else {
        writeln!(
            out,
            "Status:          Up to date (pass `--nightly` to track rolling main builds)."
        )?;
    }
    Ok(())
}

/// Execute a TUI `/update` / `/upgrade` request in a background thread and return human-readable output.
pub fn run_from_tui(command: meh_tui::commands::UpdateCommand) -> Result<String> {
    let args = UpdateArgs {
        check: command.check_only,
        nightly: command.nightly,
        version: command.version,
        from_source: command.from_source,
        with_rustxng: command.with_rustxng,
        prefix: None,
        yes: true,
        json: false,
    };
    let mut buf = Vec::new();
    run_with(&args, GITHUB_API_BASE, &mut buf, false)?;
    let mut text = String::from_utf8_lossy(&buf).trim().to_string();
    if !command.check_only {
        text.push_str("\nRestart meh (/quit then relaunch) to run the updated binary.");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(parse_semver("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("meh 0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("v1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("nightly"), None);

        assert!(is_newer_release(
            "0.1.0",
            "v0.2.0",
            &UpdateChannel::LatestStable
        ));
        assert!(!is_newer_release(
            "0.2.0",
            "v0.2.0",
            &UpdateChannel::LatestStable
        ));
        assert!(!is_newer_release(
            "0.2.0",
            "v0.1.9",
            &UpdateChannel::LatestStable
        ));
        assert!(is_newer_release(
            "0.2.0",
            "nightly",
            &UpdateChannel::Nightly
        ));
    }

    #[test]
    fn sha256_parsing_and_verification() {
        let payload = b"meow-harness-test-payload";
        let digest: String = Sha256::digest(payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let sums = format!(
            "# comment\n{digest}  meh-x86_64-unknown-linux-gnu.tar.gz\n\
             0000000000000000000000000000000000000000000000000000000000000000  other.tar.gz\n"
        );
        let parsed = parse_sha256_for_asset(&sums, "meh-x86_64-unknown-linux-gnu.tar.gz").unwrap();
        assert_eq!(parsed, digest);
        verify_sha256(payload, &parsed).unwrap();
        assert!(verify_sha256(b"tampered", &parsed).is_err());
        assert!(parse_sha256_for_asset(&sums, "missing.tar.gz").is_none());
    }

    #[test]
    fn download_url_validation_blocks_http_and_untrusted_hosts() {
        assert!(verify_download_url(
            "https://github.com/Slaviaaa2/MeowHarness/releases/download/v0.2.0/meh-x86_64-unknown-linux-gnu.tar.gz"
        )
        .is_ok());
        assert!(verify_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/foo"
        )
        .is_ok());
        assert!(verify_download_url("http://github.com/Slaviaaa2/MeowHarness/releases/a").is_err());
        assert!(verify_download_url("https://github.com/evil/repo/releases/a").is_err());
        assert!(verify_download_url("https://evil.example.com/meh.tar.gz").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_install_verifies_version_and_replaces_destination() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("new-meh");
        std::fs::write(&src, "#!/bin/sh\necho 'meh 9.9.9'\n").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();

        let dest = dir.path().join("bin").join("meh");
        let ver = install_verified_binary(&src, &dest).unwrap();
        assert_eq!(ver, "meh 9.9.9");
        assert!(dest.is_file());

        // Broken binary that fails --version must not overwrite destination.
        let bad = dir.path().join("bad-meh");
        std::fs::write(&bad, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(install_verified_binary(&bad, &dest).is_err());
        let check = Command::new(&dest).arg("--version").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&check.stdout).trim(), "meh 9.9.9");
    }

    #[cfg(unix)]
    #[test]
    fn end_to_end_release_download_with_sha256_verification() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        let Some((triple, ext)) = current_target_asset() else {
            return;
        };
        if ext != "tar.gz" {
            return;
        }
        let asset_name = format!("meh-{triple}.{ext}");
        let work = tempfile::tempdir().unwrap();
        let stage = work.path().join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let fake_bin = stage.join("meh");
        std::fs::write(&fake_bin, "#!/bin/sh\necho 'meh 9.8.7'\n").unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let archive = work.path().join(&asset_name);
        let status = Command::new("tar")
            .args([
                "-czf",
                &archive.to_string_lossy(),
                "-C",
                &stage.to_string_lossy(),
                "meh",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let archive_bytes = std::fs::read(&archive).unwrap();
        let digest: String = Sha256::digest(&archive_bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let sums_body = format!("{digest}  {asset_name}\n");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let release_json = serde_json::json!({
            "tag_name": "v9.8.7",
            "name": "Meow Harness v9.8.7",
            "published_at": "2026-11-29T00:00:00Z",
            "html_url": "https://github.com/Slaviaaa2/MeowHarness/releases/tag/v9.8.7",
            "assets": [
                {
                    "name": asset_name,
                    "browser_download_url": format!("{base}/download/{asset_name}")
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": format!("{base}/download/SHA256SUMS")
                }
            ]
        })
        .to_string();

        let server_archive = archive_bytes.clone();
        let server_sums = sums_body.clone();
        let server_release = release_json.clone();
        let server = std::thread::spawn(move || {
            // Serve check + apply (1 release + 1 release + 1 sums + 1 archive = 4 requests).
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ct, body): (&str, &[u8]) = if path.contains("/releases/") {
                    ("application/json", server_release.as_bytes())
                } else if path.ends_with("SHA256SUMS") {
                    ("text/plain", server_sums.as_bytes())
                } else {
                    ("application/octet-stream", &server_archive)
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let prefix = work.path().join("install-bin");
        let check_args = UpdateArgs {
            check: true,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
            prefix: Some(prefix.clone()),
            yes: false,
            json: true,
        };
        let mut out = Vec::new();
        run_with(&check_args, &base, &mut out, false).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(report["target_tag"], "v9.8.7");
        assert_eq!(report["update_available"], true);
        assert_eq!(report["asset_available"], true);

        let apply_args = UpdateArgs {
            check: false,
            nightly: false,
            version: None,
            from_source: false,
            with_rustxng: false,
            prefix: Some(prefix.clone()),
            yes: true,
            json: false,
        };
        out.clear();
        run_with(&apply_args, &base, &mut out, false).unwrap();
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("meh 9.8.7"), "{text}");
        let installed = prefix.join("meh");
        let ver_out = Command::new(&installed).arg("--version").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&ver_out.stdout).trim(), "meh 9.8.7");
        server.join().unwrap();
    }
}
