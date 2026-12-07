//! Persisted Projects view UI state stored inside `<phlox_dir>/ui-state.json`.
//!
//! Stores the user's active project filter, sort mode, and collapsed group sections so the
//! desktop GUI restores the same workspace view across launches.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::paths::{ensure_parent_dir, ui_state_path_from_phlox_dir};

/// Active filter applied to the Projects list view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProjectListFilter {
    /// Show all registered projects regardless of status or group.
    #[default]
    All,
    /// Show only currently running projects.
    Running,
    /// Show only projects belonging to the specified group ID.
    Group(i64),
    /// Show only projects that are not assigned to any group.
    Ungrouped,
}

/// Active sort mode applied to the Projects list view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProjectSortMode {
    /// Order by manual drag/reorder position (`sort_order`), with pinned projects first.
    #[default]
    Manual,
    /// Order currently running projects before stopped projects.
    RunningFirst,
    /// Order projects alphabetically by name (A-Z).
    NameAsc,
    /// Order projects by most recent `last_started_at` timestamp first.
    RecentlyStarted,
}

impl ProjectSortMode {
    /// All supported sort modes in UI display order.
    pub const ALL: [Self; 4] = [
        Self::Manual,
        Self::RunningFirst,
        Self::NameAsc,
        Self::RecentlyStarted,
    ];

    /// Returns a human-readable label for this sort mode.
    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual Order",
            Self::RunningFirst => "Running First",
            Self::NameAsc => "Name (A-Z)",
            Self::RecentlyStarted => "Recently Started",
        }
    }
}

/// Persisted UI preferences for the Projects panel stored at `<phlox_dir>/ui-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectsUiState {
    /// Currently selected project filter chip.
    pub selected_filter: ProjectListFilter,
    /// Currently selected sort mode.
    pub sort_mode: ProjectSortMode,
    /// Set of group IDs whose sections are currently collapsed in the Projects list.
    pub collapsed_group_ids: BTreeSet<i64>,
    /// Whether the Ungrouped section is currently collapsed in the Projects list.
    pub ungrouped_collapsed: bool,
}

/// Loads [`ProjectsUiState`] from `<phlox_dir>/ui-state.json`.
///
/// If the file does not exist, returns `Ok(ProjectsUiState::default())` without creating any files.
///
/// # Errors
///
/// Returns [`CoreError::ReadFile`] or [`CoreError::Json`] if the file exists but cannot be read
/// or parsed.
pub fn load_projects_ui_state(phlox_dir: &Path) -> Result<ProjectsUiState, CoreError> {
    let path = ui_state_path_from_phlox_dir(phlox_dir);

    if !path.is_file() {
        return Ok(ProjectsUiState::default());
    }

    let raw = fs::read_to_string(&path).map_err(|source| CoreError::ReadFile {
        path: path.clone(),
        source,
    })?;

    serde_json::from_str(&raw).map_err(|source| CoreError::Json { path, source })
}

/// Persists `state` as pretty-printed JSON (with a trailing newline) to
/// `<phlox_dir>/ui-state.json`, creating `phlox_dir` if needed.
///
/// # Errors
///
/// Returns [`CoreError::CreateDir`], [`CoreError::Json`], or [`CoreError::WriteFile`] on failure.
pub fn save_projects_ui_state(
    phlox_dir: &Path,
    state: &ProjectsUiState,
) -> Result<(), CoreError> {
    let path = ui_state_path_from_phlox_dir(phlox_dir);
    ensure_parent_dir(&path)?;

    let mut json = serde_json::to_string_pretty(state).map_err(|source| CoreError::Json {
        path: path.clone(),
        source,
    })?;
    json.push('\n');

    fs::write(&path, json).map_err(|source| CoreError::WriteFile { path, source })
}
