//! First-run onboarding state persistence stored inside `<phlox_dir>/onboarding.json`.
//!
//! Fresh `~/.phlox` directories have no `onboarding.json` file, which loads as
//! [`OnboardingStatus::Pending`] so the desktop GUI automatically opens the First-Run Onboarding
//! Wizard. Once completed or skipped, the state is persisted and auto-open is suppressed on
//! subsequent launches while still allowing the user to reopen the wizard manually.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::CoreError;
use crate::paths::{ensure_parent_dir, onboarding_state_path};

/// Completion status of the First-Run Onboarding Wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStatus {
    /// Onboarding has not been completed or skipped yet (triggers auto-open on launch).
    #[default]
    Pending,
    /// User completed the onboarding wizard.
    Completed,
    /// User explicitly skipped/dismissed the onboarding wizard.
    Skipped,
}

/// Persisted onboarding state stored at `<phlox_dir>/onboarding.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OnboardingState {
    /// Current onboarding status (`pending`, `completed`, or `skipped`).
    pub status: OnboardingStatus,
    /// Unix timestamp (seconds) when onboarding was last completed or skipped, if dismissed.
    #[serde(default)]
    pub updated_at_unix_secs: Option<u64>,
    /// Shells configured during onboarding (e.g. `["zsh"]`).
    #[serde(default)]
    pub configured_shells: Vec<String>,
    /// Whether CLI shims were confirmed installed in `~/.phlox/bin` when onboarding finished.
    #[serde(default)]
    pub shims_installed: bool,
}

impl OnboardingState {
    /// Returns `true` when Phlox should automatically open the First-Run Onboarding Wizard.
    pub fn should_auto_open(&self) -> bool {
        self.status == OnboardingStatus::Pending
    }

    /// Returns `true` when onboarding has been either completed or skipped.
    pub fn is_dismissed(&self) -> bool {
        matches!(
            self.status,
            OnboardingStatus::Completed | OnboardingStatus::Skipped
        )
    }
}

/// Errors returned while loading, saving, or resetting [`OnboardingState`].
#[derive(Debug, Error)]
pub enum OnboardingError {
    /// Creating parent directories for `onboarding.json` failed.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Reading `onboarding.json` failed.
    #[error("failed to read onboarding state file {path}: {source}")]
    ReadFile {
        /// File path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing or deleting `onboarding.json` failed.
    #[error("failed to write onboarding state file {path}: {source}")]
    WriteFile {
        /// File path that could not be written.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Parsing or serializing `onboarding.json` failed.
    #[error("failed to parse or serialize onboarding state at {path}: {source}")]
    Json {
        /// File path associated with the JSON error.
        path: PathBuf,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },
}

/// Loads [`OnboardingState`] from `<phlox_dir>/onboarding.json`.
///
/// If the file does not exist (fresh `~/.phlox`), returns `Ok(OnboardingState::default())` with
/// [`OnboardingStatus::Pending`] without creating any files.
///
/// # Errors
///
/// Returns [`OnboardingError::ReadFile`] or [`OnboardingError::Json`] if the file exists but
/// cannot be read or parsed.
pub fn load_onboarding_state(phlox_dir: &Path) -> Result<OnboardingState, OnboardingError> {
    let path = onboarding_state_path(phlox_dir);

    if !path.is_file() {
        return Ok(OnboardingState::default());
    }

    let raw = fs::read_to_string(&path).map_err(|source| OnboardingError::ReadFile {
        path: path.clone(),
        source,
    })?;

    serde_json::from_str(&raw).map_err(|source| OnboardingError::Json { path, source })
}

/// Persists `state` to `<phlox_dir>/onboarding.json`, creating `phlox_dir` if needed.
///
/// # Errors
///
/// Returns [`OnboardingError`] if creating directories, serializing, or writing fails.
pub fn save_onboarding_state(
    phlox_dir: &Path,
    state: &OnboardingState,
) -> Result<(), OnboardingError> {
    let path = onboarding_state_path(phlox_dir);
    ensure_parent_dir(&path)?;

    let mut json =
        serde_json::to_string_pretty(state).map_err(|source| OnboardingError::Json {
            path: path.clone(),
            source,
        })?;
    json.push('\n');

    fs::write(&path, json).map_err(|source| OnboardingError::WriteFile { path, source })
}

/// Marks onboarding as [`OnboardingStatus::Completed`] and persists the state under `phlox_dir`.
///
/// # Errors
///
/// Returns [`OnboardingError`] if persisting `onboarding.json` fails.
pub fn mark_onboarding_completed(
    phlox_dir: &Path,
    configured_shells: Vec<String>,
    shims_installed: bool,
) -> Result<OnboardingState, OnboardingError> {
    let state = OnboardingState {
        status: OnboardingStatus::Completed,
        updated_at_unix_secs: Some(current_unix_secs()),
        configured_shells,
        shims_installed,
    };

    save_onboarding_state(phlox_dir, &state)?;

    Ok(state)
}

/// Marks onboarding as [`OnboardingStatus::Skipped`] and persists the state under `phlox_dir`.
///
/// # Errors
///
/// Returns [`OnboardingError`] if persisting `onboarding.json` fails.
pub fn mark_onboarding_skipped(phlox_dir: &Path) -> Result<OnboardingState, OnboardingError> {
    let state = OnboardingState {
        status: OnboardingStatus::Skipped,
        updated_at_unix_secs: Some(current_unix_secs()),
        configured_shells: Vec::new(),
        shims_installed: false,
    };

    save_onboarding_state(phlox_dir, &state)?;

    Ok(state)
}

/// Removes `<phlox_dir>/onboarding.json` if present so onboarding returns to pending state.
///
/// # Errors
///
/// Returns [`OnboardingError::WriteFile`] if the file exists and cannot be removed.
pub fn reset_onboarding_state(phlox_dir: &Path) -> Result<(), OnboardingError> {
    let path = onboarding_state_path(phlox_dir);

    if !path.is_file() {
        return Ok(());
    }

    fs::remove_file(&path).map_err(|source| OnboardingError::WriteFile { path, source })
}

/// Returns the current wall-clock Unix timestamp in seconds.
fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Creates a unique temporary `.phlox` directory for isolated persistence tests.
    fn temp_phlox_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlox-onboarding-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn fresh_phlox_dir_defaults_to_pending_without_creating_files() {
        let phlox_dir = temp_phlox_dir("fresh");

        let state = load_onboarding_state(&phlox_dir).expect("load fresh state");
        assert_eq!(state.status, OnboardingStatus::Pending);
        assert!(state.should_auto_open());
        assert!(!state.is_dismissed());
        assert!(!phlox_dir.exists());
    }

    #[test]
    fn completing_and_skipping_persist_and_suppress_auto_open() {
        let phlox_dir = temp_phlox_dir("persist");

        let completed = mark_onboarding_completed(
            &phlox_dir,
            vec!["zsh".to_string()],
            true,
        )
        .expect("mark completed");
        assert!(!completed.should_auto_open());
        assert!(completed.is_dismissed());
        assert!(completed.updated_at_unix_secs.is_some());

        let reloaded = load_onboarding_state(&phlox_dir).expect("reload completed");
        assert_eq!(reloaded.status, OnboardingStatus::Completed);
        assert_eq!(reloaded.configured_shells, vec!["zsh".to_string()]);
        assert!(reloaded.shims_installed);
        assert!(!reloaded.should_auto_open());

        let skipped = mark_onboarding_skipped(&phlox_dir).expect("mark skipped");
        assert_eq!(skipped.status, OnboardingStatus::Skipped);
        assert!(!skipped.should_auto_open());

        let reloaded_skipped = load_onboarding_state(&phlox_dir).expect("reload skipped");
        assert_eq!(reloaded_skipped.status, OnboardingStatus::Skipped);
        assert!(!reloaded_skipped.should_auto_open());

        reset_onboarding_state(&phlox_dir).expect("reset state");
        let after_reset = load_onboarding_state(&phlox_dir).expect("reload after reset");
        assert!(after_reset.should_auto_open());

        let _ = fs::remove_dir_all(&phlox_dir);
    }
}
