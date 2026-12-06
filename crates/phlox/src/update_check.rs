//! One-shot startup update checker querying GitHub Releases for newer Phlox versions.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde::Deserialize;

/// GitHub API endpoint returning metadata for the latest published Phlox release.
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/im4aLL/phlox/releases/latest";

/// Fallback GitHub Releases page URL used when the API payload omits `html_url`.
pub const GITHUB_RELEASES_FALLBACK_URL: &str = "https://github.com/im4aLL/phlox/releases/latest";

/// Network timeout for the one-shot startup release check.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Information about a newer published Phlox release available on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    /// Normalized semantic version string without a leading `v` (for example `0.2.0`).
    pub version: String,
    /// Direct URL to the GitHub release page.
    pub url: String,
}

/// Subset of the GitHub Releases API JSON response used by the update checker.
#[derive(Debug, Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Non-blocking, one-shot startup update checker.
///
/// Spawns a single background HTTP request on application startup and exposes any detected
/// [`AvailableUpdate`] once the response arrives. Network errors, offline environments, and
/// rate limits are ignored silently.
pub struct UpdateChecker {
    rx: Option<mpsc::Receiver<Option<AvailableUpdate>>>,
    available: Option<AvailableUpdate>,
}

impl UpdateChecker {
    /// Creates an idle [`UpdateChecker`] that performs no network requests.
    pub fn idle() -> Self {
        Self {
            rx: None,
            available: None,
        }
    }

    /// Spawns a single background thread to check GitHub Releases once against `current_version`.
    pub fn spawn_once(current_version: impl Into<String>) -> Self {
        let current = current_version.into();
        let (tx, rx) = mpsc::channel();

        let _ = thread::Builder::new()
            .name("phlox-update-check".to_string())
            .spawn(move || {
                let update = fetch_available_update(&current);
                let _ = tx.send(update);
            });

        Self {
            rx: Some(rx),
            available: None,
        }
    }

    /// Polls the background one-shot check without blocking.
    ///
    /// Returns `true` once when a newer release is discovered so the UI can re-render.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else {
            return false;
        };

        match rx.try_recv() {
            Ok(result) => {
                self.rx = None;
                if result.is_some() {
                    self.available = result;
                    return true;
                }
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                false
            }
        }
    }

    /// Returns the discovered [`AvailableUpdate`], if a newer release is available.
    pub fn available(&self) -> Option<&AvailableUpdate> {
        self.available.as_ref()
    }
}

/// Fetches the latest GitHub release metadata and returns an [`AvailableUpdate`] when newer.
fn fetch_available_update(current_version: &str) -> Option<AvailableUpdate> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(REQUEST_TIMEOUT)
        .timeout_read(REQUEST_TIMEOUT)
        .build();

    let user_agent = format!("phlox/{current_version}");
    let response = agent
        .get(GITHUB_LATEST_RELEASE_API)
        .set("User-Agent", &user_agent)
        .set("Accept", "application/vnd.github+json")
        .call()
        .ok()?;

    let body = response.into_string().ok()?;
    extract_available_update(&body, current_version)
}

/// Parses a GitHub Releases JSON payload and returns an [`AvailableUpdate`] if newer than `current_version`.
pub fn extract_available_update(payload: &str, current_version: &str) -> Option<AvailableUpdate> {
    let release: GithubLatestRelease = serde_json::from_str(payload).ok()?;

    if release.draft || release.prerelease {
        return None;
    }

    if !is_newer_version(&release.tag_name, current_version) {
        return None;
    }

    let version = normalize_version(&release.tag_name).to_string();
    let url = if release.html_url.starts_with("https://") {
        release.html_url
    } else {
        GITHUB_RELEASES_FALLBACK_URL.to_string()
    };

    Some(AvailableUpdate { version, url })
}

/// Strips an optional leading `v`/`V` and surrounding whitespace from a version tag.
fn normalize_version(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

/// Parses a semantic version into `(major, minor, patch, is_prerelease)`.
fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let normalized = normalize_version(raw);
    let without_build = normalized.split('+').next()?;
    let (core, is_prerelease) = match without_build.split_once('-') {
        Some((core, _)) => (core, true),
        None => (without_build, false),
    };

    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    Some((major, minor, patch, is_prerelease))
}

/// Returns `true` when `candidate` represents a strictly newer semantic version than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let (Some(cand), Some(curr)) = (parse_semver(candidate), parse_semver(current)) else {
        return false;
    };

    let cand_core = (cand.0, cand.1, cand.2);
    let curr_core = (curr.0, curr.1, curr.2);

    if cand_core != curr_core {
        return cand_core > curr_core;
    }

    // Same core version: a stable release is newer than a pre-release.
    !cand.3 && curr.3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("v0.2.0", "0.1.0"));
        assert!(is_newer_version("0.1.1", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(is_newer_version("v0.1.0", "0.1.0-beta.1"));

        assert!(!is_newer_version("v0.1.0", "0.1.0"));
        assert!(!is_newer_version("v0.0.9", "0.1.0"));
        assert!(!is_newer_version("v0.1.0-rc.1", "0.1.0"));
        assert!(!is_newer_version("invalid", "0.1.0"));
    }

    #[test]
    fn extracts_newer_release_with_github_url() {
        let payload = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/im4aLL/phlox/releases/tag/v0.2.0",
            "draft": false,
            "prerelease": false
        }"#;

        let update = extract_available_update(payload, "0.1.0").expect("should detect update");
        assert_eq!(update.version, "0.2.0");
        assert_eq!(
            update.url,
            "https://github.com/im4aLL/phlox/releases/tag/v0.2.0"
        );
    }

    #[test]
    fn ignores_same_version_draft_and_prerelease_payloads() {
        let same_version = r#"{
            "tag_name": "v0.1.0",
            "html_url": "https://github.com/im4aLL/phlox/releases/tag/v0.1.0",
            "draft": false,
            "prerelease": false
        }"#;
        assert!(extract_available_update(same_version, "0.1.0").is_none());

        let draft = r#"{
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/im4aLL/phlox/releases/tag/v0.3.0",
            "draft": true,
            "prerelease": false
        }"#;
        assert!(extract_available_update(draft, "0.1.0").is_none());

        let prerelease = r#"{
            "tag_name": "v0.3.0-rc.1",
            "html_url": "https://github.com/im4aLL/phlox/releases/tag/v0.3.0-rc.1",
            "draft": false,
            "prerelease": true
        }"#;
        assert!(extract_available_update(prerelease, "0.1.0").is_none());
    }

    #[test]
    fn falls_back_to_releases_url_when_html_url_missing() {
        let payload = r#"{
            "tag_name": "v0.2.1",
            "html_url": "",
            "draft": false,
            "prerelease": false
        }"#;

        let update = extract_available_update(payload, "0.1.0").expect("should detect update");
        assert_eq!(update.version, "0.2.1");
        assert_eq!(update.url, GITHUB_RELEASES_FALLBACK_URL);
    }
}
