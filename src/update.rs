//! Update checking against the project's GitHub releases.
//!
//! The latest published release (drafts and pre-releases excluded) is read
//! from the GitHub API; its tag (`v1.2.3` or `1.2.3`) is compared with this
//! build's version. An automatic check runs at most once a day; the answer is
//! cached in `update.json` in the settings folder so a known update is still
//! shown without asking GitHub again. `ROWCRAFT_NO_UPDATE_CHECK` turns the
//! automatic check off (the manual one still works).

use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// GitHub repository the releases are published in.
pub const REPO: &str = "gcs-consulting/rowcraft";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const CACHE_FILE: &str = "update.json";
const AUTO_INTERVAL: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    /// Version without a leading "v".
    pub version: String,
    /// Release page on GitHub.
    pub page: String,
    /// Installer for this platform, when the release has one.
    #[serde(default)]
    pub download: Option<String>,
    /// GitHub's checksum of the installer ("sha256:…").
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub notes: String,
}

impl Release {
    pub fn is_newer(&self) -> bool {
        is_newer(&self.version, CURRENT)
    }
    /// The installer when there is one, else the release page.
    pub fn link(&self) -> &str {
        self.download.as_deref().unwrap_or(&self.page)
    }
}

pub enum Outcome {
    /// A release newer than this build.
    Available(Release),
    UpToDate,
    Failed(String),
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    checked_at: u64,
    #[serde(default)]
    latest: Option<Release>,
    /// Version the user chose to skip.
    #[serde(default)]
    skipped: Option<String>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn load_cache() -> Cache {
    crate::store::config_dir()
        .and_then(|d| std::fs::read_to_string(d.join(CACHE_FILE)).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_cache(c: &Cache) {
    if let (Some(dir), Ok(text)) = (crate::store::config_dir(), serde_json::to_string_pretty(c)) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(CACHE_FILE), text);
    }
}

/// Remember that the user does not want to hear about this version again.
pub fn skip(version: &str) {
    let mut c = load_cache();
    c.skipped = Some(version.to_string());
    save_cache(&c);
}

/// Numeric parts of a version ("v1.2.3-beta" → [1, 2, 3]); None when it isn't one.
fn parts(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    core.split('.').map(|p| p.parse().ok()).collect()
}

/// Whether `latest` is a higher version than `current` ("1.10" > "1.9", "1.2" == "1.2.0").
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parts(latest), parts(current)) {
        (Some(mut a), Some(mut b)) => {
            let n = a.len().max(b.len());
            a.resize(n, 0);
            b.resize(n, 0);
            a > b
        }
        _ => false,
    }
}

/// The installer name this platform's build scripts produce.
fn asset_matches(name: &str) -> bool {
    let n = name.to_lowercase();
    if cfg!(target_os = "macos") {
        n.ends_with(".dmg")
    } else if cfg!(target_os = "windows") {
        n.ends_with(".exe")
    } else {
        n.ends_with(".appimage") || n.ends_with(".deb") || n.ends_with(".tar.gz")
    }
}

fn parse_release(v: &serde_json::Value) -> Result<Release, String> {
    let tag = v["tag_name"].as_str().ok_or("The release has no tag")?;
    let version = tag.trim().trim_start_matches(['v', 'V']).to_string();
    if parts(&version).is_none() {
        return Err(format!("The latest release tag \"{tag}\" is not a version number"));
    }
    let page = v["html_url"].as_str().map(str::to_string).unwrap_or_else(|| format!("https://github.com/{REPO}/releases/latest"));
    let asset = v["assets"].as_array().and_then(|assets| assets.iter().find(|a| a["name"].as_str().is_some_and(asset_matches)));
    let download = asset.and_then(|a| a["browser_download_url"].as_str()).map(str::to_string);
    let digest = asset.and_then(|a| a["digest"].as_str()).map(str::to_string);
    let notes = v["body"].as_str().unwrap_or("").trim().to_string();
    Ok(Release { version, page, download, digest, notes })
}

/// Ask GitHub for the latest release (blocking).
pub fn fetch_latest() -> Result<Option<Release>, String> {
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(20)).build();
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = agent
        .get(&url)
        .set("User-Agent", &format!("Rowcraft/{CURRENT}"))
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call();
    match resp {
        Ok(r) => {
            let text = r.into_string().map_err(|e| format!("Couldn't read GitHub's answer: {e}"))?;
            let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("Couldn't read GitHub's answer: {e}"))?;
            parse_release(&v).map(Some)
        }
        // No release published yet (or the repository isn't public).
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(403 | 429, _)) => Err("GitHub's request limit was reached; try again later".into()),
        Err(ureq::Error::Status(code, _)) => Err(format!("GitHub answered with status {code}")),
        Err(ureq::Error::Transport(t)) => Err(format!("Couldn't reach GitHub: {t}")),
    }
}

/// Check in the background; `manual` ignores the daily limit and a skipped version.
/// `None` means an automatic check had nothing to do. `wake` runs when the answer is ready.
pub fn check(manual: bool, wake: impl FnOnce() + Send + 'static) -> Option<Receiver<Outcome>> {
    let mut cache = load_cache();
    if !manual {
        if std::env::var_os("ROWCRAFT_NO_UPDATE_CHECK").is_some() {
            return None;
        }
        if now().saturating_sub(cache.checked_at) < AUTO_INTERVAL {
            // Checked recently: report a known update from the cache, without the network.
            let rel = cache.latest.filter(|r| r.is_newer() && cache.skipped.as_deref() != Some(r.version.as_str()))?;
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(Outcome::Available(rel));
            wake();
            return Some(rx);
        }
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let outcome = match fetch_latest() {
            Ok(latest) => {
                cache.checked_at = now();
                cache.latest = latest.clone();
                save_cache(&cache);
                match latest {
                    Some(r) if r.is_newer() && (manual || cache.skipped.as_deref() != Some(r.version.as_str())) => Outcome::Available(r),
                    _ => Outcome::UpToDate,
                }
            }
            Err(e) => Outcome::Failed(e),
        };
        let _ = tx.send(outcome);
        wake();
    });
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("0.1.1", "0.1"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(is_newer("v1.0.0-rc1", "0.9.0"));
    }

    #[test]
    fn reads_a_release() {
        let v = serde_json::json!({
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/gcs-consulting/rowcraft/releases/tag/v0.2.0",
            "body": "Fixes\n",
            "assets": [
                {"name": "Rowcraft-0.2.0.dmg", "browser_download_url": "https://example.com/a.dmg", "digest": "sha256:abc"},
                {"name": "Rowcraft-Setup-0.2.0.exe", "browser_download_url": "https://example.com/a.exe"}
            ]
        });
        let r = parse_release(&v).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.notes, "Fixes");
        if cfg!(target_os = "macos") {
            assert_eq!(r.download.as_deref(), Some("https://example.com/a.dmg"));
            assert_eq!(r.digest.as_deref(), Some("sha256:abc"));
        } else if cfg!(target_os = "windows") {
            assert_eq!(r.download.as_deref(), Some("https://example.com/a.exe"));
        }
        assert!(parse_release(&serde_json::json!({"tag_name": "latest"})).is_err());
    }
}
