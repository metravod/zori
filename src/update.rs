//! `zori update` — self-update for installs that are not managed by Homebrew.
//!
//! The release workflow publishes `zori-<tag>-<target>.tar.gz` plus one
//! `SHA256SUMS` per release (see `.github/workflows/release.yml`), so an
//! update is: read the latest tag, download the archive for this machine's
//! target triple, check its digest against `SHA256SUMS`, then atomically
//! rename the fresh binary over the running exe. Homebrew-managed installs
//! (the exe resolves into a `Cellar/` dir) are told to `brew upgrade` instead.
//!
//! The console offers the same two steps from the browser: [`check`] answers
//! `GET /api/version` and [`apply`] backs `POST /api/update` (see
//! `ui::version`).

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

const REPO: &str = "metravod/zori";
/// The Homebrew tap that ships zori.
pub const TAP: &str = "metravod/tap";
const API_LATEST: &str = "https://api.github.com/repos/metravod/zori/releases/latest";
const DOWNLOAD: &str = "https://github.com/metravod/zori/releases/download";
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

/// Entry point for `zori update`. With `check`, only reports what is
/// available; `force` reinstalls even when the versions match.
pub fn run(check: bool, force: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let running = running()?;

    if running.brew {
        println!(
            "zori is managed by Homebrew ({})\nrun: brew upgrade {TAP}/zori",
            running.exe.display()
        );
        return Ok(());
    }

    let tag = latest_tag(&agent())?;
    let latest = semver(&tag).with_context(|| format!("parsing release tag '{tag}'"))?;
    let mine = semver(current).with_context(|| format!("parsing own version '{current}'"))?;

    if !force && latest <= mine {
        println!("zori is up to date ({current}; latest release {tag})");
        return Ok(());
    }
    if check {
        println!("zori {current} → {tag} available at github.com/{REPO}/releases");
        return Ok(());
    }

    let installed = apply(&tag, |stage| println!("{stage}"))?;
    println!("updated {} → {}", installed.exe.display(), installed.tag);
    Ok(())
}

/// The running binary and who owns it.
pub struct Running {
    pub exe: PathBuf,
    /// Homebrew owns the exe: only `brew upgrade` may swap it.
    pub brew: bool,
}

/// Where this zori runs from, canonicalised so a brew shim's symlink into the
/// cellar shows.
pub fn running() -> Result<Running> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("resolving the running zori binary")?;
    Ok(Running {
        brew: brew_managed(&exe),
        exe,
    })
}

/// What one look at GitHub found.
#[derive(Debug)]
pub struct Check {
    /// The newest published release tag.
    pub tag: String,
    /// That release is newer than the running binary.
    pub newer: bool,
    pub brew: bool,
}

/// The console's release check: the latest tag and whether it is newer.
pub fn check() -> Result<Check> {
    let running = running()?;
    let tag = latest_tag(&agent())?;
    let newer = semver(&tag).with_context(|| format!("parsing release tag '{tag}'"))?
        > semver(env!("CARGO_PKG_VERSION"))?;
    Ok(Check {
        newer,
        tag,
        brew: running.brew,
    })
}

/// Where an update is, for whoever shows its progress.
#[derive(Debug)]
pub enum Stage {
    Downloading {
        asset: String,
    },
    /// Verified against `SHA256SUMS`: extracting, smoke-testing and renaming
    /// over the exe.
    Installing,
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stage::Downloading { asset } => write!(f, "downloading {asset} …"),
            Stage::Installing => write!(f, "installing …"),
        }
    }
}

/// A swap that worked.
pub struct Installed {
    pub tag: String,
    /// The exe that was replaced, as resolved *before* the rename: on Linux
    /// `current_exe()` reads `… (deleted)` afterwards, so a restart must use
    /// this path.
    pub exe: PathBuf,
}

/// Download release `tag` for this machine, check it against `SHA256SUMS`
/// and rename it over the running exe. `progress` hears each stage as it
/// begins; a Homebrew install is refused.
pub fn apply(tag: &str, mut progress: impl FnMut(Stage)) -> Result<Installed> {
    let running = running()?;
    if running.brew {
        bail!("zori is managed by Homebrew: run brew upgrade {TAP}/zori");
    }

    let agent = agent();
    let target = target_triple()?;
    let asset = format!("zori-{tag}-{target}.tar.gz");
    progress(Stage::Downloading {
        asset: asset.clone(),
    });

    let sums = fetch(&agent, &format!("{DOWNLOAD}/{tag}/SHA256SUMS"), 1024 * 1024)?;
    let want = checksum_for(
        std::str::from_utf8(&sums).context("SHA256SUMS is not utf-8")?,
        &asset,
    )
    .with_context(|| format!("no checksum for {asset} in SHA256SUMS"))?;
    let archive = fetch(
        &agent,
        &format!("{DOWNLOAD}/{tag}/{asset}"),
        MAX_ARCHIVE_BYTES,
    )?;
    let got = crate::artifacts::sha256_hex(&archive);
    if got != want {
        bail!("checksum mismatch for {asset}: got {got}, want {want}");
    }

    progress(Stage::Installing);
    let binary = extract_zori(&archive).context("extracting zori from the archive")?;
    install(&running.exe, &binary, tag)?;
    Ok(Installed {
        tag: tag.to_owned(),
        exe: running.exe,
    })
}

/// True when the running exe lives in a Homebrew cellar — the brew shim
/// symlinks into `…/Cellar/zori/<ver>/bin/zori`, so canonicalising first
/// surfaces it on both macOS and Linux brew prefixes.
fn brew_managed(exe: &Path) -> bool {
    exe.components().any(|c| c.as_os_str() == "Cellar")
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}

fn latest_tag(agent: &ureq::Agent) -> Result<String> {
    let mut req = agent
        .get(API_LATEST)
        .header("User-Agent", concat!("zori/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = std::env::var("GITHUB_TOKEN").ok().filter(|t| !t.is_empty()) {
        req = req.header("Authorization", &format!("Bearer {token}"));
    }
    let mut resp = req.call().context("asking GitHub for the latest release")?;
    let body = resp
        .body_mut()
        .read_to_vec()
        .context("reading the release response")?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).context("parsing the release response")?;
    json["tag_name"]
        .as_str()
        .map(str::to_owned)
        .context("release response has no tag_name")
}

fn fetch(agent: &ureq::Agent, url: &str, limit: usize) -> Result<Vec<u8>> {
    agent
        .get(url)
        .header("User-Agent", concat!("zori/", env!("CARGO_PKG_VERSION")))
        .call()
        .with_context(|| format!("downloading {url}"))?
        .body_mut()
        .with_config()
        .limit(limit as u64)
        .read_to_vec()
        .with_context(|| format!("reading {url}"))
}

fn target_triple() -> Result<&'static str> {
    triple_for(std::env::consts::ARCH, std::env::consts::OS)
}

/// The release matrix (`release.yml`) ships exactly these four triples.
fn triple_for(arch: &str, os: &str) -> Result<&'static str> {
    match (arch, os) {
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        ("aarch64", "linux") => Ok("aarch64-unknown-linux-gnu"),
        ("x86_64", "macos") => Ok("x86_64-apple-darwin"),
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        _ => bail!("no prebuilt zori archive for {arch}-{os}"),
    }
}

/// `SHA256SUMS` is `sha256sum` output: `<hex>  <name>` per line.
fn checksum_for(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        (name.trim() == asset).then(|| hash.to_owned())
    })
}

fn extract_zori(archive: &[u8]) -> Result<Vec<u8>> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?;
        let names: Vec<_> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        if names == [std::ffi::OsStr::new("zori")] {
            let mut buf = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut buf)?;
            return Ok(buf);
        }
    }
    bail!("archive has no top-level 'zori' binary")
}

/// Stage next to the exe, smoke-test it, then rename over the running
/// binary — a rename is atomic and Linux/macOS let it replace a running exe.
fn install(exe: &Path, binary: &[u8], tag: &str) -> Result<()> {
    let dir = exe.parent().context("exe has no parent dir")?;
    let staged = dir.join(format!(
        ".{}.zori-staged",
        exe.file_name().unwrap_or_default().to_string_lossy()
    ));

    let install = |staged: &Path| -> Result<()> {
        std::fs::write(staged, binary).with_context(|| format!("writing {}", staged.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o755))?;
        }
        let mut probe = std::process::Command::new(staged);
        crate::auth::scrub_std_command(&mut probe);
        let out = probe
            .arg("--version")
            .output()
            .context("smoke-testing the staged binary")?;
        let version = String::from_utf8_lossy(&out.stdout);
        let want = format!("zori {}", tag.trim_start_matches('v'));
        if !out.status.success() || version.trim() != want {
            bail!("staged binary reports '{version:?}', want '{want}'");
        }
        std::fs::rename(staged, exe).with_context(|| format!("replacing {}", exe.display()))?;
        Ok(())
    };

    let result = install(&staged);
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}

/// Loose semver for our `vX.Y.Z` tags — good enough to tell newer from older.
fn semver(s: &str) -> Result<(u64, u64, u64)> {
    let core = s
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let mut parts = core.split('.');
    let mut next = || {
        parts
            .next()
            .and_then(|p| p.parse().ok())
            .with_context(|| format!("'{s}' is not vX.Y.Z"))
    };
    Ok((next()?, next()?, next()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_and_orders() {
        assert_eq!(semver("v0.4.2").unwrap(), (0, 4, 2));
        assert_eq!(semver("0.4.10").unwrap(), (0, 4, 10));
        assert_eq!(semver("v1.0.0-rc.1").unwrap(), (1, 0, 0));
        assert!(semver("v0.4.10").unwrap() > semver("0.4.9").unwrap());
        assert!(semver("nope").is_err());
        assert!(semver("v1.2").is_err());
    }

    #[test]
    fn checksum_finds_the_matching_line() {
        let sums = "aaa  zori-v0.4.2-x86_64-unknown-linux-gnu.tar.gz\n\
                    bbb  zori-v0.4.2-aarch64-apple-darwin.tar.gz\n";
        assert_eq!(
            checksum_for(sums, "zori-v0.4.2-aarch64-apple-darwin.tar.gz"),
            Some("bbb".to_owned())
        );
        assert_eq!(checksum_for(sums, "nope.tar.gz"), None);
    }

    #[test]
    fn triple_covers_the_release_matrix() {
        assert_eq!(
            triple_for("x86_64", "linux").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            triple_for("aarch64", "macos").unwrap(),
            "aarch64-apple-darwin"
        );
        assert!(triple_for("riscv64", "linux").is_err());
        assert!(triple_for("x86_64", "windows").is_err());
    }

    #[test]
    fn only_a_cellar_exe_is_brew_managed() {
        assert!(brew_managed(Path::new(
            "/opt/homebrew/Cellar/zori/0.5.1/bin/zori"
        )));
        assert!(brew_managed(Path::new(
            "/home/linuxbrew/.linuxbrew/Cellar/zori/0.5.1/bin/zori"
        )));
        assert!(!brew_managed(Path::new("/home/dev/.local/bin/zori")));
        assert!(!brew_managed(Path::new("/usr/local/bin/zori")));
    }

    #[test]
    fn the_running_binary_is_resolved_and_not_replaced_in_place() {
        // The test binary stands in for any zori: an existing file, outside a
        // cellar, whose parent can take the staged copy.
        let running = running().unwrap();
        assert!(running.exe.is_file());
        assert!(!running.brew);
        assert!(running.exe.parent().is_some());
    }

    #[test]
    fn stages_read_as_progress_lines() {
        assert_eq!(
            Stage::Downloading {
                asset: "zori-v0.5.1-x86_64-unknown-linux-gnu.tar.gz".to_owned()
            }
            .to_string(),
            "downloading zori-v0.5.1-x86_64-unknown-linux-gnu.tar.gz …"
        );
        assert_eq!(Stage::Installing.to_string(), "installing …");
    }
}
