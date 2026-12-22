//! Pure organization helpers and group modal form state for the Projects view.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use phlox_core::{Project, ProjectGroup, ProjectListFilter, ProjectSortMode};

/// Whether the group modal is creating a new group or renaming an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupFormMode {
    /// Creating a new project group.
    Create,
    /// Renaming an existing project group identified by its SQLite ID.
    Rename {
        /// Stable SQLite primary key of the group being renamed.
        group_id: i64,
    },
}

/// Editable form state backing the Create / Rename Group modal dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupFormState {
    /// Whether creating a new group or renaming an existing one.
    pub mode: GroupFormMode,
    /// Current group name text entered by the user.
    pub name: String,
    /// Latest validation or persistence error shown inside the modal.
    pub error: Option<String>,
}

impl GroupFormState {
    /// Creates an empty form state for creating a new project group.
    pub fn new_create() -> Self {
        Self {
            mode: GroupFormMode::Create,
            name: String::new(),
            error: None,
        }
    }

    /// Creates a form state pre-populated with `group`'s current name for renaming.
    pub fn new_rename(group: &ProjectGroup) -> Self {
        Self {
            mode: GroupFormMode::Rename { group_id: group.id },
            name: group.name.clone(),
            error: None,
        }
    }
}

/// Returns `true` if `project` matches `query_lower` case-insensitively across its name, domain,
/// PHP version, database engine, or root path.
pub fn project_matches_search(project: &Project, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }

    if project.name.to_ascii_lowercase().contains(query_lower) {
        return true;
    }

    if project.domain.to_ascii_lowercase().contains(query_lower) {
        return true;
    }

    if project
        .php_version
        .to_ascii_lowercase()
        .contains(query_lower)
    {
        return true;
    }

    if project
        .db_engine
        .as_deref()
        .is_some_and(|engine| engine.to_ascii_lowercase().contains(query_lower))
    {
        return true;
    }

    project
        .root_path
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains(query_lower)
}

/// Sorts `items` in place using `sort_mode`, always placing pinned projects before unpinned ones.
pub fn sort_projects(
    items: &mut [&Project],
    running_ids: &BTreeSet<i64>,
    sort_mode: ProjectSortMode,
) {
    items.sort_by(|a, b| compare_projects(a, b, running_ids, sort_mode));
}

/// Compares two projects with pinned priority first, followed by the active [`ProjectSortMode`].
fn compare_projects(
    a: &Project,
    b: &Project,
    running_ids: &BTreeSet<i64>,
    sort_mode: ProjectSortMode,
) -> Ordering {
    let pin_cmp = b.is_pinned.cmp(&a.is_pinned);

    if pin_cmp != Ordering::Equal {
        return pin_cmp;
    }

    match sort_mode {
        ProjectSortMode::Manual => a
            .sort_order
            .cmp(&b.sort_order)
            .then_with(|| compare_name_and_id(a, b)),
        ProjectSortMode::RunningFirst => {
            let a_running = running_ids.contains(&a.id);
            let b_running = running_ids.contains(&b.id);

            b_running
                .cmp(&a_running)
                .then_with(|| a.sort_order.cmp(&b.sort_order))
                .then_with(|| compare_name_and_id(a, b))
        }
        ProjectSortMode::NameAsc => compare_name_and_id(a, b),
        ProjectSortMode::RecentlyStarted => b
            .last_started_at
            .cmp(&a.last_started_at)
            .then_with(|| compare_name_and_id(a, b)),
    }
}

/// Deterministic tie-breaker comparing case-insensitive project name ASC, then SQLite ID ASC.
fn compare_name_and_id(a: &Project, b: &Project) -> Ordering {
    a.name
        .to_ascii_lowercase()
        .cmp(&b.name.to_ascii_lowercase())
        .then_with(|| a.id.cmp(&b.id))
}

/// Filters `projects` by `filter` and `search_query`, then sorts the matching references using
/// `sort_mode` and `running_ids`.
pub fn filter_and_sort_projects<'a>(
    projects: &'a [Project],
    running_ids: &BTreeSet<i64>,
    filter: ProjectListFilter,
    sort_mode: ProjectSortMode,
    search_query: &str,
) -> Vec<&'a Project> {
    let query_lower = search_query.trim().to_ascii_lowercase();

    let mut filtered: Vec<&'a Project> = projects
        .iter()
        .filter(|project| project_matches_filter(project, running_ids, filter))
        .filter(|project| project_matches_search(project, &query_lower))
        .collect();

    sort_projects(&mut filtered, running_ids, sort_mode);

    filtered
}

/// Returns `true` when `project` satisfies the active [`ProjectListFilter`].
fn project_matches_filter(
    project: &Project,
    running_ids: &BTreeSet<i64>,
    filter: ProjectListFilter,
) -> bool {
    match filter {
        ProjectListFilter::All => true,
        ProjectListFilter::Running => running_ids.contains(&project.id),
        ProjectListFilter::Group(group_id) => project.group_id == Some(group_id),
        ProjectListFilter::Ungrouped => project.group_id.is_none(),
    }
}

/// Computes a new ID order by removing `dragged_id` (if present) and inserting it at `target_id`'s
/// index in `current_ids`.
///
/// Supports both same-group drags and cross-group drops where `dragged_id` is not yet in
/// `current_ids`. Returns `None` if `dragged_id == target_id` or `target_id` is not found.
pub fn compute_reordered_ids(
    current_ids: &[i64],
    dragged_id: i64,
    target_id: i64,
) -> Option<Vec<i64>> {
    if dragged_id == target_id {
        return None;
    }

    let target_index = current_ids.iter().position(|id| *id == target_id)?;
    let mut reordered: Vec<i64> = current_ids
        .iter()
        .copied()
        .filter(|id| *id != dragged_id)
        .collect();
    let insert_index = target_index.min(reordered.len());

    reordered.insert(insert_index, dragged_id);

    Some(reordered)
}

/// Computes a new ID order by shifting `item_id` by `delta` (`-1` for up, `+1` for down).
///
/// Returns `None` if `delta == 0`, `item_id` is not found, or the target position is out of bounds.
pub fn compute_moved_ids(current_ids: &[i64], item_id: i64, delta: isize) -> Option<Vec<i64>> {
    if delta == 0 {
        return None;
    }

    let index = current_ids.iter().position(|id| *id == item_id)?;
    let target_index = index.checked_add_signed(delta)?;

    if target_index >= current_ids.len() {
        return None;
    }

    let mut reordered = current_ids.to_vec();
    let item = reordered.remove(index);
    reordered.insert(target_index, item);

    Some(reordered)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Helper constructing a deterministic [`Project`] fixture for organization tests.
    #[allow(clippy::too_many_arguments)]
    fn make_project(
        id: i64,
        name: &str,
        domain: &str,
        php_version: &str,
        db_engine: Option<&str>,
        root_path: &str,
        group_id: Option<i64>,
        sort_order: i64,
        is_pinned: bool,
        last_started_at: Option<i64>,
    ) -> Project {
        Project {
            id,
            name: name.to_string(),
            slug: name.to_ascii_lowercase().replace(' ', "-"),
            domain: domain.to_string(),
            protocol: "http".to_string(),
            root_path: PathBuf::from(root_path),
            public_subfolder: None,
            php_version: php_version.to_string(),
            composer_version: None,
            web_server: phlox_core::WebServer::Apache,
            db_engine: db_engine.map(str::to_string),
            db_version: None,
            db_name: None,
            group_id,
            sort_order,
            is_pinned,
            last_started_at,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn group_form_state_initializes_create_and_rename_modes() {
        let create = GroupFormState::new_create();
        assert_eq!(create.mode, GroupFormMode::Create);
        assert!(create.name.is_empty());
        assert!(create.error.is_none());

        let group = ProjectGroup {
            id: 42,
            name: "Clients".to_string(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        };
        let rename = GroupFormState::new_rename(&group);
        assert_eq!(rename.mode, GroupFormMode::Rename { group_id: 42 });
        assert_eq!(rename.name, "Clients");
        assert!(rename.error.is_none());
    }

    #[test]
    fn sort_projects_respects_all_modes_and_keeps_pinned_first() {
        let projects = [
            make_project(
                1,
                "Zebra",
                "zebra.test",
                "8.4.23",
                None,
                "/srv/zebra",
                None,
                2,
                true,
                Some(100),
            ),
            make_project(
                2,
                "Alpha",
                "alpha.test",
                "8.4.23",
                None,
                "/srv/alpha",
                None,
                0,
                false,
                Some(500),
            ),
            make_project(
                3,
                "Beta",
                "beta.test",
                "8.3.32",
                None,
                "/srv/beta",
                None,
                1,
                false,
                None,
            ),
            make_project(
                4,
                "Delta",
                "delta.test",
                "8.4.23",
                None,
                "/srv/delta",
                None,
                3,
                true,
                None,
            ),
        ];
        let running = BTreeSet::from([3]);

        // Manual: pinned first (Zebra sort_order 2, Delta sort_order 3), then unpinned (Alpha 0, Beta 1).
        let mut manual: Vec<&Project> = projects.iter().collect();
        sort_projects(&mut manual, &running, ProjectSortMode::Manual);
        assert_eq!(
            manual.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 4, 2, 3]
        );

        // RunningFirst: pinned first (1, 4), then running unpinned (3), then stopped unpinned (2).
        let mut running_first: Vec<&Project> = projects.iter().collect();
        sort_projects(&mut running_first, &running, ProjectSortMode::RunningFirst);
        assert_eq!(
            running_first.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 4, 3, 2]
        );

        // NameAsc: pinned alphabetical (Delta, Zebra), then unpinned alphabetical (Alpha, Beta).
        let mut name_asc: Vec<&Project> = projects.iter().collect();
        sort_projects(&mut name_asc, &running, ProjectSortMode::NameAsc);
        assert_eq!(
            name_asc.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![4, 1, 2, 3]
        );

        // RecentlyStarted: pinned by last_started_at DESC (1 Some(100), 4 None), then unpinned (2 Some(500), 3 None).
        let mut recent: Vec<&Project> = projects.iter().collect();
        sort_projects(&mut recent, &running, ProjectSortMode::RecentlyStarted);
        assert_eq!(
            recent.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 4, 2, 3]
        );
    }

    #[test]
    fn project_matches_search_checks_name_domain_php_db_and_path() {
        let project = make_project(
            1,
            "Acme Shop",
            "acme.local",
            "8.4.23",
            Some("postgresql"),
            "/Users/dev/work/acme-store",
            None,
            0,
            false,
            None,
        );

        assert!(project_matches_search(&project, ""));
        assert!(project_matches_search(&project, "acme"));
        assert!(project_matches_search(&project, "acme.local"));
        assert!(project_matches_search(&project, "8.4"));
        assert!(project_matches_search(&project, "postgres"));
        assert!(project_matches_search(&project, "acme-store"));
        assert!(!project_matches_search(&project, "mysql"));
        assert!(!project_matches_search(&project, "wordpress"));
    }

    #[test]
    fn filter_and_sort_projects_handles_all_filter_variants_and_search() {
        let projects = vec![
            make_project(
                1,
                "Client API",
                "api.test",
                "8.4.23",
                Some("mysql"),
                "/srv/api",
                Some(10),
                1,
                false,
                None,
            ),
            make_project(
                2,
                "Client Web",
                "web.test",
                "8.3.32",
                Some("mariadb"),
                "/srv/web",
                Some(10),
                0,
                false,
                None,
            ),
            make_project(
                3,
                "Personal Blog",
                "blog.test",
                "8.4.23",
                None,
                "/srv/blog",
                None,
                0,
                false,
                None,
            ),
        ];
        let running = BTreeSet::from([1, 3]);

        let all = filter_and_sort_projects(
            &projects,
            &running,
            ProjectListFilter::All,
            ProjectSortMode::NameAsc,
            "",
        );
        assert_eq!(all.iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 2, 3]);

        let only_running = filter_and_sort_projects(
            &projects,
            &running,
            ProjectListFilter::Running,
            ProjectSortMode::NameAsc,
            "",
        );
        assert_eq!(
            only_running.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 3]
        );

        let group_ten = filter_and_sort_projects(
            &projects,
            &running,
            ProjectListFilter::Group(10),
            ProjectSortMode::Manual,
            "",
        );
        assert_eq!(
            group_ten.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![2, 1]
        );

        let ungrouped = filter_and_sort_projects(
            &projects,
            &running,
            ProjectListFilter::Ungrouped,
            ProjectSortMode::Manual,
            "",
        );
        assert_eq!(ungrouped.iter().map(|p| p.id).collect::<Vec<_>>(), vec![3]);

        let searched = filter_and_sort_projects(
            &projects,
            &running,
            ProjectListFilter::All,
            ProjectSortMode::NameAsc,
            "  MARIA ",
        );
        assert_eq!(searched.iter().map(|p| p.id).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn compute_reordered_ids_handles_same_group_and_cross_group_drops() {
        assert_eq!(compute_reordered_ids(&[1, 2, 3], 3, 1), Some(vec![3, 1, 2]));
        assert_eq!(compute_reordered_ids(&[1, 2, 3], 1, 3), Some(vec![2, 3, 1]));
        assert_eq!(
            compute_reordered_ids(&[10, 20, 30], 99, 20),
            Some(vec![10, 99, 20, 30])
        );
        assert_eq!(compute_reordered_ids(&[1, 2, 3], 2, 2), None);
        assert_eq!(compute_reordered_ids(&[1, 2, 3], 1, 99), None);
    }

    #[test]
    fn compute_moved_ids_enforces_bounds_and_shifts_correctly() {
        assert_eq!(compute_moved_ids(&[1, 2, 3], 2, -1), Some(vec![2, 1, 3]));
        assert_eq!(compute_moved_ids(&[1, 2, 3], 2, 1), Some(vec![1, 3, 2]));
        assert_eq!(compute_moved_ids(&[1, 2, 3], 1, -1), None);
        assert_eq!(compute_moved_ids(&[1, 2, 3], 3, 1), None);
        assert_eq!(compute_moved_ids(&[1, 2, 3], 99, 1), None);
        assert_eq!(compute_moved_ids(&[1, 2, 3], 2, 0), None);
    }
}
