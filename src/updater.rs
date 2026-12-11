//! Self-update from GitHub Releases.
//!
//! The release workflow publishes `RustPad.exe` on every new version tag. On startup
//! (and from Help > Check for Updates) the app asks the GitHub API for the latest
//! release, compares versions, and can download the new exe and swap it in place.

use serde::Deserialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const REPO: &str = "WakfuYT/rustpad";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const ASSET: &str = "RustPad.exe";
const OLD_EXE: &str = "RustPad.old.exe";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub page: String,
    pub notes: String,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<GhAsset>,
}

pub fn releases_page() -> String {
    format!("https://github.com/{REPO}/releases")
}

fn parse(v: &str) -> Vec<u64> {
    v.trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    parse(candidate) > parse(current)
}

/// Returns the latest release if it is newer than this build.
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = ureq::get(&url)
        .set("User-Agent", "RustPad-updater")
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(15))
        .call();
    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(e) => return Err(format!("Update check failed: {e}")),
    };
    let r: GhRelease = resp.into_json().map_err(|e| format!("Update check failed: {e}"))?;
    if r.draft || r.prerelease {
        return Ok(None);
    }
    let version = r.tag_name.trim_start_matches(['v', 'V']).to_string();
    if !is_newer(&version, VERSION) {
        return Ok(None);
    }
    let asset = r
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(ASSET))
        .ok_or_else(|| format!("Release v{version} has no {ASSET} attached yet"))?;
    Ok(Some(Release {
        version,
        url: asset.browser_download_url.clone(),
        page: r.html_url,
        notes: r.body.unwrap_or_default(),
    }))
}

/// Downloads the release and replaces the running exe. Returns the exe path to relaunch.
pub fn install(rel: &Release) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let tmp = exe.with_file_name("RustPad.download.tmp");
    let old = exe.with_file_name(OLD_EXE);

    let resp = ureq::get(&rel.url)
        .set("User-Agent", "RustPad-updater")
        .timeout(std::time::Duration::from_secs(300))
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(200 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Download failed: {e}"))?;
    if bytes.len() < 512 * 1024 || !bytes.starts_with(b"MZ") {
        return Err("Downloaded file is not a valid Windows executable".into());
    }
    fs::write(&tmp, &bytes).map_err(|e| write_error(&exe, e))?;

    // Windows allows renaming a running exe, but not overwriting it.
    let _ = fs::remove_file(&old);
    if let Err(e) = fs::rename(&exe, &old) {
        let _ = fs::remove_file(&tmp);
        return Err(write_error(&exe, e));
    }
    if let Err(e) = fs::rename(&tmp, &exe) {
        let _ = fs::rename(&old, &exe);
        return Err(write_error(&exe, e));
    }
    Ok(exe)
}

fn write_error(exe: &Path, e: std::io::Error) -> String {
    format!(
        "Could not replace {} ({e}). Move RustPad to a folder you can write to, or download the update manually.",
        exe.display()
    )
}

/// Removes the previous exe left behind by an update.
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(exe.with_file_name(OLD_EXE));
        let _ = fs::remove_file(exe.with_file_name("RustPad.download.tmp"));
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn versions() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }
}
