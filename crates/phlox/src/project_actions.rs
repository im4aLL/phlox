//! Asynchronous project lifecycle IPC controller (Start, Stop, Restart) for the `phlox` GUI.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use phlox_core::{IpcClient, ProjectRunState, ProjectRuntimeState};

/// Duration before transient project lifecycle success notices auto-dismiss.
pub const NOTICE_AUTO_DISMISS_AFTER: Duration = Duration::from_secs(30);

/// Lifecycle action triggered by the user for a single project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectActionKind {
    /// Start serving the project.
    Start,
    /// Stop serving the project.
    Stop,
    /// Restart the project's serving configuration.
    Restart,
}

impl ProjectActionKind {
    /// Returns a concise present-participle label for in-flight UI badges.
    pub fn in_progress_label(self) -> &'static str {
        match self {
            Self::Start => "Starting...",
            Self::Stop => "Stopping...",
            Self::Restart => "Restarting...",
        }
    }

    /// Returns a past-tense verb for status banners after completion.
    pub fn completed_verb(self) -> &'static str {
        match self {
            Self::Start => "Started",
            Self::Stop => "Stopped",
            Self::Restart => "Restarted",
        }
    }

    /// Returns a lowercase infinitive verb for error messages.
    pub fn infinitive_verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// Result message delivered back to the UI thread when an off-thread lifecycle IPC call finishes.
struct ProjectActionOutcome {
    project_id: i64,
    project_name: String,
    action: ProjectActionKind,
    result: Result<ProjectRuntimeState, String>,
    is_batch: bool,
    custom_notice: Option<String>,
    custom_error: Option<String>,
}

/// Tracks live running project states and executes Start/Stop/Restart IPC calls off the UI thread.
pub struct ProjectLifecycleController {
    running_projects: BTreeMap<i64, ProjectRuntimeState>,
    pending_actions: BTreeMap<i64, ProjectActionKind>,
    tx: Sender<ProjectActionOutcome>,
    rx: Receiver<ProjectActionOutcome>,
    last_error: Option<String>,
    last_notice: Option<String>,
    last_notice_at: Option<Instant>,
    had_completed_start: bool,
}

impl ProjectLifecycleController {
    /// Creates an empty [`ProjectLifecycleController`] with no running projects.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();

        Self {
            running_projects: BTreeMap::new(),
            pending_actions: BTreeMap::new(),
            tx,
            rx,
            last_error: None,
            last_notice: None,
            last_notice_at: None,
            had_completed_start: false,
        }
    }

    /// Replaces the cached running project map with fresh snapshots returned by `phloxd`.
    pub fn apply_states(&mut self, states: Vec<ProjectRuntimeState>) {
        self.running_projects.clear();

        for state in states {
            if state.state == ProjectRunState::Running {
                self.running_projects.insert(state.project_id, state);
            }
        }
    }

    /// Clears cached running states (for example when `phloxd` disconnects).
    pub fn clear_running_states(&mut self) {
        self.running_projects.clear();
    }

    /// Returns `true` if `project_id` is currently reported as running by `phloxd`.
    pub fn is_running(&self, project_id: i64) -> bool {
        self.running_projects.contains_key(&project_id)
    }

    /// Returns `true` if at least one project is currently running under `phloxd`.
    pub fn has_running_projects(&self) -> bool {
        !self.running_projects.is_empty()
    }

    /// Returns the number of projects currently reported as running by `phloxd`.
    pub fn running_count(&self) -> usize {
        self.running_projects.len()
    }

    /// Iterates over all live [`ProjectRuntimeState`] entries currently running under `phloxd`.
    pub fn running_states(&self) -> impl Iterator<Item = &ProjectRuntimeState> {
        self.running_projects.values()
    }

    /// Returns the live [`ProjectRuntimeState`] for `project_id` when running.
    pub fn runtime_state(&self, project_id: i64) -> Option<&ProjectRuntimeState> {
        self.running_projects.get(&project_id)
    }

    /// Returns the in-flight [`ProjectActionKind`] for `project_id`, if any.
    pub fn pending_action(&self, project_id: i64) -> Option<ProjectActionKind> {
        self.pending_actions.get(&project_id).copied()
    }

    /// Returns `true` if any project currently has an in-flight [`ProjectActionKind::Stop`] action.
    pub fn has_pending_stop(&self) -> bool {
        self.pending_actions
            .values()
            .any(|action| *action == ProjectActionKind::Stop)
    }

    /// Returns `true` if any project ID in `ids` currently has an in-flight lifecycle action.
    pub fn has_pending_for_ids(&self, ids: &[i64]) -> bool {
        ids.iter()
            .any(|project_id| self.pending_actions.contains_key(project_id))
    }

    /// Returns the set of project IDs currently reported as running by `phloxd`.
    pub fn running_project_ids(&self) -> BTreeSet<i64> {
        self.running_projects.keys().copied().collect()
    }

    /// Returns `true` once if a `Start` or `Restart` action completed successfully since the last call.
    pub fn take_completed_start(&mut self) -> bool {
        std::mem::replace(&mut self.had_completed_start, false)
    }

    /// Returns the latest lifecycle error message, if any.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clears the latest lifecycle error message.
    pub fn clear_last_error(&mut self) {
        self.last_error = None;
    }

    /// Returns the latest lifecycle success notice, if any.
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }

    /// Clears the latest lifecycle success notice.
    pub fn clear_last_notice(&mut self) {
        self.last_notice = None;
        self.last_notice_at = None;
    }

    /// Dispatches a Start, Stop, or Restart IPC request on a background thread.
    ///
    /// Ignores duplicate requests if an action is already in flight for `project_id`.
    pub fn dispatch(
        &mut self,
        client: IpcClient,
        project_id: i64,
        project_name: String,
        action: ProjectActionKind,
    ) {
        if self.pending_actions.contains_key(&project_id) {
            return;
        }

        self.pending_actions.insert(project_id, action);
        self.last_error = None;
        self.last_notice = None;
        self.last_notice_at = None;

        let tx = self.tx.clone();

        thread::spawn(move || {
            let result = match action {
                ProjectActionKind::Start => client.start_project(project_id),
                ProjectActionKind::Stop => client.stop_project(project_id),
                ProjectActionKind::Restart => client.restart_project(project_id),
            }
            .map_err(|err| err.to_string());

            let _ = tx.send(ProjectActionOutcome {
                project_id,
                project_name,
                action,
                result,
                is_batch: false,
                custom_notice: None,
                custom_error: None,
            });
        });
    }

    /// Dispatches sequential `Stop` IPC requests for all `targets` (`(project_id, project_name)`)
    /// on a single background thread.
    ///
    /// Skips any project that already has an action in flight.
    pub fn dispatch_stop_all(&mut self, client: IpcClient, targets: Vec<(i64, String)>) {
        self.dispatch_batch_stop(client, targets, None);
    }

    /// Dispatches sequential `Stop` IPC requests for `targets` on a single background thread,
    /// optionally scoped to `group_label` for the combined completion notice.
    ///
    /// Skips any project that already has an action in flight.
    pub fn dispatch_batch_stop(
        &mut self,
        client: IpcClient,
        targets: Vec<(i64, String)>,
        group_label: Option<String>,
    ) {
        self.dispatch_batch(client, targets, ProjectActionKind::Stop, group_label);
    }

    /// Dispatches sequential `Start` IPC requests for `targets` on a single background thread,
    /// optionally scoped to `group_label` for the combined completion notice.
    ///
    /// Skips any project that already has an action in flight.
    pub fn dispatch_batch_start(
        &mut self,
        client: IpcClient,
        targets: Vec<(i64, String)>,
        group_label: Option<String>,
    ) {
        self.dispatch_batch(client, targets, ProjectActionKind::Start, group_label);
    }

    /// Shared sequential batch dispatcher for `Start` and `Stop` lifecycle actions.
    fn dispatch_batch(
        &mut self,
        client: IpcClient,
        targets: Vec<(i64, String)>,
        action: ProjectActionKind,
        group_label: Option<String>,
    ) {
        let queued: Vec<(i64, String)> = targets
            .into_iter()
            .filter(|(project_id, _)| !self.pending_actions.contains_key(project_id))
            .collect();

        if queued.is_empty() {
            return;
        }

        for (project_id, _) in &queued {
            self.pending_actions.insert(*project_id, action);
        }

        self.last_error = None;
        self.last_notice = None;
        self.last_notice_at = None;

        let tx = self.tx.clone();
        let total = queued.len();

        thread::spawn(move || {
            let mut succeeded_count = 0usize;
            let mut failed_count = 0usize;
            let mut last_error_message: Option<String> = None;

            for (idx, (project_id, project_name)) in queued.into_iter().enumerate() {
                let result = match action {
                    ProjectActionKind::Start => client.start_project(project_id),
                    ProjectActionKind::Stop => client.stop_project(project_id),
                    ProjectActionKind::Restart => client.restart_project(project_id),
                }
                .map_err(|err| err.to_string());

                match &result {
                    Ok(_) => succeeded_count += 1,
                    Err(err) => {
                        failed_count += 1;
                        last_error_message = Some(err.clone());
                    }
                }

                let is_final = idx + 1 == total;
                let is_scoped_batch = total > 1 || group_label.is_some();

                let custom_notice =
                    if is_final && is_scoped_batch && failed_count == 0 && succeeded_count > 0 {
                        Some(format_batch_notice(
                            action.completed_verb(),
                            succeeded_count,
                            group_label.as_deref(),
                        ))
                    } else {
                        None
                    };

                let custom_error = if is_final && is_scoped_batch && failed_count > 0 {
                    Some(format_batch_error(
                        action,
                        succeeded_count,
                        failed_count,
                        group_label.as_deref(),
                        last_error_message.as_deref().unwrap_or("unknown error"),
                    ))
                } else {
                    None
                };

                let _ = tx.send(ProjectActionOutcome {
                    project_id,
                    project_name,
                    action,
                    result,
                    is_batch: true,
                    custom_notice,
                    custom_error,
                });
            }
        });
    }

    /// Drains completed background lifecycle actions, updates cached project states, and
    /// auto-dismisses expired lifecycle notices.
    ///
    /// Returns `true` if any state changed or at least one action is still in flight so the UI
    /// repaints promptly.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;

        while let Ok(outcome) = self.rx.try_recv() {
            changed = true;
            self.pending_actions.remove(&outcome.project_id);

            match outcome.result {
                Ok(state) => {
                    if matches!(
                        outcome.action,
                        ProjectActionKind::Start | ProjectActionKind::Restart
                    ) {
                        self.had_completed_start = true;
                    }

                    if state.state == ProjectRunState::Running {
                        self.running_projects
                            .insert(outcome.project_id, state.clone());
                    } else {
                        self.running_projects.remove(&outcome.project_id);
                    }

                    if let Some(batch_err) = outcome.custom_error {
                        self.last_notice = None;
                        self.last_notice_at = None;
                        self.last_error = Some(batch_err);
                    } else if !outcome.is_batch || self.last_error.is_none() {
                        if !outcome.is_batch {
                            self.last_error = None;
                        }

                        self.last_notice = Some(outcome.custom_notice.unwrap_or_else(|| {
                            format!(
                                "{} \"{}\" ({}).",
                                outcome.action.completed_verb(),
                                outcome.project_name,
                                state.url
                            )
                        }));
                        self.last_notice_at = Some(Instant::now());
                    }
                }
                Err(err) => {
                    self.last_notice = None;
                    self.last_notice_at = None;
                    self.last_error = Some(outcome.custom_error.unwrap_or_else(|| {
                        format!(
                            "Failed to {} \"{}\": {err}",
                            outcome.action.infinitive_verb(),
                            outcome.project_name
                        )
                    }));
                }
            }
        }

        if let Some(shown_at) = self.last_notice_at {
            if shown_at.elapsed() >= NOTICE_AUTO_DISMISS_AFTER {
                self.last_notice = None;
                self.last_notice_at = None;
                changed = true;
            }
        }

        changed || !self.pending_actions.is_empty()
    }
}

impl Default for ProjectLifecycleController {
    fn default() -> Self {
        Self::new()
    }
}

/// Formats a combined completion notice for a batch lifecycle action.
fn format_batch_notice(verb: &str, count: usize, group_label: Option<&str>) -> String {
    let noun = if count == 1 { "project" } else { "projects" };

    match group_label {
        Some(label) => format!("{verb} {count} {noun} in \"{label}\"."),
        None => format!("{verb} {count} {noun}."),
    }
}

/// Formats a combined error message for a batch lifecycle action when at least one project fails.
fn format_batch_error(
    action: ProjectActionKind,
    succeeded_count: usize,
    failed_count: usize,
    group_label: Option<&str>,
    last_error: &str,
) -> String {
    if succeeded_count > 0 {
        let noun = if succeeded_count == 1 {
            "project"
        } else {
            "projects"
        };

        match group_label {
            Some(label) => format!(
                "{} {succeeded_count} {noun} in \"{label}\", but {failed_count} failed: {last_error}",
                action.completed_verb()
            ),
            None => format!(
                "{} {succeeded_count} {noun}, but {failed_count} failed: {last_error}",
                action.completed_verb()
            ),
        }
    } else {
        let noun = if failed_count == 1 {
            "project"
        } else {
            "projects"
        };

        match group_label {
            Some(label) => format!(
                "Failed to {} {failed_count} {noun} in \"{label}\": {last_error}",
                action.infinitive_verb()
            ),
            None => format!(
                "Failed to {} {failed_count} {noun}: {last_error}",
                action.infinitive_verb()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_running_and_stopped_states_cleanly() {
        let mut controller = ProjectLifecycleController::new();

        assert!(!controller.is_running(1));

        controller.apply_states(vec![
            ProjectRuntimeState {
                project_id: 1,
                state: ProjectRunState::Running,
                php_version: "8.4.23".to_string(),
                domain: "blog.test".to_string(),
                url: "http://blog.test".to_string(),
                memory_bytes: Some(48 * 1024 * 1024),
                memory_shared: false,
            },
            ProjectRuntimeState {
                project_id: 2,
                state: ProjectRunState::Stopped,
                php_version: "8.3.32".to_string(),
                domain: "shop.test".to_string(),
                url: "http://shop.test".to_string(),
                memory_bytes: None,
                memory_shared: false,
            },
        ]);

        assert!(controller.is_running(1));
        assert!(!controller.is_running(2));
        assert_eq!(
            controller.runtime_state(1).map(|state| state.url.as_str()),
            Some("http://blog.test")
        );

        controller.clear_running_states();
        assert!(!controller.is_running(1));
    }

    #[test]
    fn clears_last_notice_and_error_independently() {
        let mut controller = ProjectLifecycleController::new();
        controller.last_notice = Some("Started blog".to_string());
        controller.last_error = Some("Failed to stop shop".to_string());

        controller.clear_last_notice();
        assert!(controller.last_notice().is_none());
        assert_eq!(controller.last_error(), Some("Failed to stop shop"));

        controller.clear_last_error();
        assert!(controller.last_error().is_none());
    }

    #[test]
    fn auto_dismisses_notice_after_timeout() {
        let mut controller = ProjectLifecycleController::new();
        controller.last_notice = Some("Started \"blog\" (http://blog.test).".to_string());
        controller.last_notice_at = Some(Instant::now() - NOTICE_AUTO_DISMISS_AFTER);

        assert!(controller.poll());
        assert!(controller.last_notice().is_none());
        assert!(controller.last_notice_at.is_none());
    }

    #[test]
    fn keeps_fresh_notice_until_timeout_elapses() {
        let mut controller = ProjectLifecycleController::new();
        controller.last_notice = Some("Stopped \"blog\" (http://blog.test).".to_string());
        controller.last_notice_at = Some(Instant::now());

        assert!(!controller.poll());
        assert_eq!(
            controller.last_notice(),
            Some("Stopped \"blog\" (http://blog.test).")
        );
    }

    #[test]
    fn tracks_pending_ids_running_ids_and_completed_starts() {
        let mut controller = ProjectLifecycleController::new();
        controller.pending_actions.insert(7, ProjectActionKind::Start);

        assert!(controller.has_pending_for_ids(&[3, 7]));
        assert!(!controller.has_pending_for_ids(&[3, 9]));

        let running_state = ProjectRuntimeState {
            project_id: 7,
            state: ProjectRunState::Running,
            php_version: "8.4.23".to_string(),
            domain: "blog.test".to_string(),
            url: "http://blog.test".to_string(),
            memory_bytes: None,
            memory_shared: false,
        };

        let _ = controller.tx.send(ProjectActionOutcome {
            project_id: 7,
            project_name: "Blog".to_string(),
            action: ProjectActionKind::Start,
            result: Ok(running_state),
            is_batch: false,
            custom_notice: None,
            custom_error: None,
        });

        assert!(controller.poll());
        assert!(!controller.has_pending_for_ids(&[7]));
        assert_eq!(controller.running_project_ids(), BTreeSet::from([7]));
        assert!(controller.take_completed_start());
        assert!(!controller.take_completed_start());
    }

    #[test]
    fn formats_batch_notices_for_global_and_group_scopes() {
        assert_eq!(
            format_batch_notice("Stopped", 3, None),
            "Stopped 3 projects."
        );
        assert_eq!(
            format_batch_notice("Started", 2, Some("Client Work")),
            "Started 2 projects in \"Client Work\"."
        );
        assert_eq!(
            format_batch_notice("Stopped", 1, Some("Solo")),
            "Stopped 1 project in \"Solo\"."
        );
    }

    #[test]
    fn mixed_batch_outcomes_retain_earlier_error_and_emit_combined_failure() {
        let mut controller = ProjectLifecycleController::new();
        controller.pending_actions.insert(1, ProjectActionKind::Start);
        controller.pending_actions.insert(2, ProjectActionKind::Start);
        controller.pending_actions.insert(3, ProjectActionKind::Start);

        let state_2 = ProjectRuntimeState {
            project_id: 2,
            state: ProjectRunState::Running,
            php_version: "8.4.23".to_string(),
            domain: "two.test".to_string(),
            url: "http://two.test".to_string(),
            memory_bytes: None,
            memory_shared: false,
        };
        let state_3 = ProjectRuntimeState {
            project_id: 3,
            state: ProjectRunState::Running,
            php_version: "8.4.23".to_string(),
            domain: "three.test".to_string(),
            url: "http://three.test".to_string(),
            memory_bytes: None,
            memory_shared: false,
        };

        // First project fails, second succeeds (intermediate): earlier error must not be wiped.
        let _ = controller.tx.send(ProjectActionOutcome {
            project_id: 1,
            project_name: "One".to_string(),
            action: ProjectActionKind::Start,
            result: Err("port conflict".to_string()),
            is_batch: true,
            custom_notice: None,
            custom_error: None,
        });
        let _ = controller.tx.send(ProjectActionOutcome {
            project_id: 2,
            project_name: "Two".to_string(),
            action: ProjectActionKind::Start,
            result: Ok(state_2),
            is_batch: true,
            custom_notice: None,
            custom_error: None,
        });

        assert!(controller.poll());
        assert!(controller.is_running(2));
        assert!(controller.last_notice().is_none());
        assert_eq!(
            controller.last_error(),
            Some("Failed to start \"One\": port conflict")
        );

        // Final project succeeds with combined batch error summary.
        let combined_err = format_batch_error(
            ProjectActionKind::Start,
            2,
            1,
            Some("Work"),
            "port conflict",
        );
        let _ = controller.tx.send(ProjectActionOutcome {
            project_id: 3,
            project_name: "Three".to_string(),
            action: ProjectActionKind::Start,
            result: Ok(state_3),
            is_batch: true,
            custom_notice: None,
            custom_error: Some(combined_err.clone()),
        });

        assert!(controller.poll());
        assert!(controller.is_running(3));
        assert!(controller.last_notice().is_none());
        assert_eq!(controller.last_error(), Some(combined_err.as_str()));
        assert_eq!(
            combined_err,
            "Started 2 projects in \"Work\", but 1 failed: port conflict"
        );
        assert_eq!(
            format_batch_error(ProjectActionKind::Start, 0, 2, Some("Work"), "daemon busy"),
            "Failed to start 2 projects in \"Work\": daemon busy"
        );
    }
}
