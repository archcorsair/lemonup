//! The Install results marked to install together, and the run that
//! installs them one at a time.
//!
//! Marks are kept apart from the results on screen, so they stay while the
//! search changes, and any list of addons the sheet shows can mark into them.

use std::collections::VecDeque;

use lemonup_core::known_addons::{KnownAddon, KnownSource};

use super::direct_install::known_direct_request;
use super::render_install_search::{InstalledCopy, install_error_advice, rate_limited_advice};
use super::{
    App, AppAction, DetailMode, PendingWagoInstallRequest, SearchInstallState, SearchPaneState,
    StatusKind, WagoInstallSource,
};
use crate::github::GithubTokenSource;
use crate::source_error::{SourceError, SourceErrorKind};
use crate::wago::WagoSearchResult;

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// An addon marked to install: the row it was marked on, and the known
/// addon behind it when the row is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MarkedAddon {
    pub(crate) result: WagoSearchResult,
    pub(crate) known: Option<KnownAddon>,
}

impl MarkedAddon {
    pub(crate) fn id(&self) -> &str {
        &self.result.id
    }

    pub(crate) fn name(&self) -> &str {
        &self.result.display_name
    }
}

/// The marked addons, in the order they were marked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallMarks {
    items: Vec<MarkedAddon>,
}

impl InstallMarks {
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.items.iter().any(|item| item.id() == id)
    }

    /// Marks `addon`, or unmarks it when it is marked.
    pub(crate) fn toggle(&mut self, addon: MarkedAddon) {
        if self.contains(addon.id()) {
            self.remove(addon.id());
        } else {
            self.items.push(addon);
        }
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.items.retain(|item| item.id() != id);
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn items(&self) -> &[MarkedAddon] {
        &self.items
    }
}

/// Where one addon of a run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunState {
    Waiting,
    Installing,
    /// Installed, with something to say about it.
    Installed(Option<String>),
    /// A copy you said no to replacing or reinstalling.
    Kept,
    /// Didn't install: what to do about it.
    Failed(String),
    /// The run stopped before it got to this one.
    NotTried,
}

/// One addon of a run, in the order it was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunRow {
    pub(crate) id: String,
    pub(crate) name: String,
    /// Where it installs from.
    pub(crate) source: &'static str,
    /// Already in the addon list when the run started: it installs again
    /// over your copy.
    pub(crate) reinstall: bool,
    pub(crate) state: RunState,
}

/// An addon of the run that didn't install, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BatchFailure {
    pub(crate) name: String,
    pub(crate) advice: String,
}

/// How a run went, once it is over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BatchSummary {
    pub(crate) total: usize,
    pub(crate) installed: Vec<String>,
    /// Copies you said no to replacing or reinstalling.
    pub(crate) skipped: Vec<String>,
    pub(crate) failed: Vec<BatchFailure>,
    /// Left when the run stopped early.
    pub(crate) not_tried: Vec<String>,
    /// Every addon of the run, in the order it was selected.
    pub(crate) rows: Vec<RunRow>,
    /// Installed, with something to say about it (the list wasn't read
    /// again, or CurseForge also manages it).
    pub(crate) warnings: Vec<String>,
    /// An addon installed but the addon list couldn't be read again after it.
    pub(crate) unrefreshed: bool,
}

impl BatchSummary {
    /// Whether nothing went wrong: every addon installed, or was one you
    /// chose to keep your copy of.
    pub(crate) fn all_well(&self) -> bool {
        self.failed.is_empty() && self.not_tried.is_empty() && !self.unrefreshed
    }
}

/// Installing the marked addons, one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallBatch {
    queue: VecDeque<MarkedAddon>,
    /// The addon installing now, or waiting on its question.
    current: Option<MarkedAddon>,
    /// Esc asked to stop once the current addon is done.
    stopping: bool,
    summary: BatchSummary,
    /// The ids of the addons that installed or were skipped.
    settled: Vec<String>,
    /// Taken off the queue because their source stopped answering.
    dropped: Vec<String>,
    /// Every addon, in the order it was selected, and where it is.
    rows: Vec<RunRow>,
    /// The id of the addon that finished last, whatever the outcome.
    last_done: Option<String>,
}

impl InstallBatch {
    /// A run of the marked addons. Those with an id in `reinstalls` are
    /// already in the addon list and install again over your copy.
    pub(crate) fn new(marks: &InstallMarks, reinstalls: &[String]) -> Self {
        Self {
            queue: marks.items().iter().cloned().collect(),
            current: None,
            stopping: false,
            settled: Vec::new(),
            dropped: Vec::new(),
            last_done: None,
            rows: marks
                .items()
                .iter()
                .map(|addon| RunRow {
                    id: addon.id().to_string(),
                    name: addon.name().to_string(),
                    // Known addons install from GitHub, the rest from Wago.io.
                    source: if addon.known.is_some() {
                        "GitHub"
                    } else {
                        "Wago.io"
                    },
                    reinstall: reinstalls.iter().any(|id| id == addon.id()),
                    state: RunState::Waiting,
                })
                .collect(),
            summary: BatchSummary {
                total: marks.len(),
                ..BatchSummary::default()
            },
        }
    }

    /// Every addon of the run and where it is.
    pub(crate) fn rows(&self) -> &[RunRow] {
        &self.rows
    }

    fn set_state(&mut self, id: &str, state: RunState) {
        if !matches!(state, RunState::Installing | RunState::NotTried) {
            self.last_done = Some(id.to_string());
        }
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.state = state;
        }
    }

    /// The addon the screen is about: the one installing now, else the one
    /// that finished last (a question about it may still be open).
    pub(crate) fn focus_id(&self) -> Option<&str> {
        self.current
            .as_ref()
            .map(MarkedAddon::id)
            .or(self.last_done.as_deref())
    }

    pub(crate) fn total(&self) -> usize {
        self.summary.total
    }

    /// Which addon of the run the current one is, counted from 1.
    pub(crate) fn position(&self) -> usize {
        let summary = &self.summary;
        summary.installed.len()
            + summary.skipped.len()
            + summary.failed.len()
            + self.dropped.len()
            + 1
    }

    /// What the answer to the CurseForge question about the addon that just
    /// installed says on its row: `None` once it's marked, else why not.
    pub(crate) fn note_curseforge(&mut self, problem: Option<String>) {
        if self.current.is_some() {
            return;
        }
        let Some(id) = self.last_done.clone() else {
            return;
        };
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id)
            && matches!(row.state, RunState::Installed(_))
        {
            row.state = RunState::Installed(problem);
        }
    }

    /// Which addon of the run the screen is about, counted from 1: the one
    /// installing now, else the one that finished last.
    pub(crate) fn shown_position(&self) -> usize {
        let position = if self.current.is_some() {
            self.position()
        } else {
            self.position().saturating_sub(1)
        };
        position.clamp(1, self.total().max(1))
    }

    pub(crate) fn current(&self) -> Option<&MarkedAddon> {
        self.current.as_ref()
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopping
    }

    /// Whether every addon is done or the run stopped: nothing installs or
    /// waits, and nothing more will start.
    pub(crate) fn is_over(&self) -> bool {
        self.current.is_none() && (self.queue.is_empty() || self.stopping)
    }

    /// Makes the next addon the current one.
    pub(crate) fn start_next(&mut self) -> Option<MarkedAddon> {
        if self.current.is_some() || self.stopping {
            return None;
        }
        self.current = self.queue.pop_front();
        if let Some(id) = self.current.as_ref().map(|addon| addon.id().to_string()) {
            self.set_state(&id, RunState::Installing);
        }
        self.current.clone()
    }

    /// The current addon is installed.
    pub(crate) fn installed(&mut self, warning: Option<String>) {
        if let Some(done) = self.current.take() {
            self.set_state(done.id(), RunState::Installed(warning.clone()));
            if let Some(warning) = warning {
                self.summary
                    .warnings
                    .push(format!("{}: {warning}", done.name()));
            }
            self.summary.installed.push(done.name().to_string());
            self.settled.push(done.id().to_string());
        }
    }

    /// The current addon installed, but the addon list couldn't be read
    /// again after it: nothing more starts.
    pub(crate) fn installed_unrefreshed(&mut self, warning: String) {
        self.installed(Some(warning));
        self.summary.unrefreshed = true;
        self.stopping = true;
    }

    /// Takes the queued addons `same_source` picks off the queue, never to
    /// start: their source refused the last one in a way they would hit too.
    pub(crate) fn drop_queued(&mut self, same_source: impl Fn(&MarkedAddon) -> bool) {
        let (dropped, kept): (VecDeque<_>, VecDeque<_>) =
            self.queue.drain(..).partition(|addon| same_source(addon));
        self.queue = kept;
        for addon in &dropped {
            self.set_state(addon.id(), RunState::NotTried);
        }
        self.dropped
            .extend(dropped.iter().map(|addon| addon.name().to_string()));
    }

    /// The current addon was skipped: you said no to replacing your copy.
    pub(crate) fn skipped(&mut self) {
        if let Some(done) = self.current.take() {
            self.set_state(done.id(), RunState::Kept);
            self.summary.skipped.push(done.name().to_string());
            self.settled.push(done.id().to_string());
        }
    }

    /// The current addon didn't install.
    pub(crate) fn failed(&mut self, advice: String) {
        if let Some(done) = self.current.take() {
            self.set_state(done.id(), RunState::Failed(advice.clone()));
            self.summary.failed.push(BatchFailure {
                name: done.name().to_string(),
                advice,
            });
        }
    }

    /// Nothing more starts. The current addon still finishes.
    pub(crate) fn stop(&mut self) {
        self.stopping = true;
    }

    /// How the run went. The addons it never got to are "not tried".
    pub(crate) fn summary(&self) -> BatchSummary {
        let mut summary = self.summary.clone();
        summary.not_tried = self
            .dropped
            .iter()
            .cloned()
            .chain(self.queue.iter().map(|addon| addon.name().to_string()))
            .collect();
        summary.rows = self
            .rows
            .iter()
            .cloned()
            .map(|mut row| {
                if matches!(row.state, RunState::Waiting | RunState::Installing) {
                    row.state = RunState::NotTried;
                }
                row
            })
            .collect();
        summary
    }

    /// The ids of the addons that installed or were skipped: they are
    /// unmarked, so what is left marked is what enter tries again.
    pub(crate) fn settled_ids(&self) -> &[String] {
        &self.settled
    }
}

/// Which addons left a failure would hit too: all of them without a
/// connection; those from the same source when it refused the key or asked
/// to slow down; none for a failure of this addon alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureReach {
    ThisOne,
    SameSource,
    All,
}

fn failure_reach(kind: SourceErrorKind) -> FailureReach {
    match kind {
        SourceErrorKind::NoConnection => FailureReach::All,
        SourceErrorKind::KeyRejected | SourceErrorKind::SlowDown => FailureReach::SameSource,
        _ => FailureReach::ThisOne,
    }
}

impl App {
    /// Whether a result can be marked: only one enter would install or
    /// reinstall. Not a CurseForge-only addon, and not a known addon already
    /// linked, which enter doesn't reinstall. A Wago.io addon already linked
    /// can be: the run reinstalls it, asking first like enter does.
    pub(super) fn result_markable(&self, result: &WagoSearchResult) -> bool {
        match self.search_pane.known_entry(result) {
            Some(addon) => self.known_addon_installable(addon),
            None => true,
        }
    }

    /// Whether a marked addon is already in the addon list, linked to it on
    /// Wago.io, so installing it again reinstalls it over your copy.
    pub(super) fn marked_reinstall(&self, addon: &MarkedAddon) -> bool {
        addon.known.is_none()
            && matches!(
                self.installed_copy(&addon.result),
                Some(InstalledCopy { linked: true })
            )
    }

    /// Whether the result the cursor is on can be marked.
    pub(super) fn cursor_result_markable(&self) -> bool {
        self.search_pane.results_focused()
            && self
                .search_pane
                .selected_result()
                .is_some_and(|result| self.result_markable(result))
    }

    /// Whether space does something on the result the cursor is on: marks
    /// it, or unmarks it, even when it can't be marked any more.
    pub(super) fn cursor_space_works(&self) -> bool {
        self.cursor_result_markable()
            || (self.search_pane.results_focused()
                && self
                    .search_pane
                    .selected_result()
                    .is_some_and(|result| self.search_pane.is_marked(&result.id)))
    }

    /// Space on a result: marks it, or unmarks it.
    pub(super) fn toggle_mark_actions(&self) -> Vec<AppAction> {
        if !self.search_pane.results_focused() {
            return vec![];
        }
        let Some(result) = self.search_pane.selected_result() else {
            return vec![];
        };
        if !self.cursor_space_works() {
            // Only known addons can't be marked: Wago.io results always can.
            let why = match self.search_pane.known_entry(result) {
                Some(addon) if addon.source == KnownSource::CurseForgeOnly => {
                    "Only on CurseForge. LemonUp can't install it.".to_string()
                }
                // Enter never reinstalls a linked known addon.
                _ => format!("{} is already in your addon list.", result.display_name),
            };
            return vec![AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Note,
                DetailMode::Search,
                &why,
            ))];
        }
        let addon = MarkedAddon {
            result: result.clone(),
            known: self.search_pane.known_entry(result).cloned(),
        };
        vec![AppAction::SetSearchPaneState(
            self.search_pane.toggle_mark(addon),
        )]
    }

    /// Enter with addons marked: they install one at a time, starting with
    /// the next pass of the event loop.
    pub(super) fn start_batch_actions(&self) -> Vec<AppAction> {
        let problem = |kind: StatusKind, text: &str| {
            vec![AppAction::SetStatus(self.dashboard_status_for(
                kind,
                DetailMode::Search,
                text,
            ))]
        };
        if self.search_pane.busy() {
            return vec![];
        }
        if let Some(busy) = self.install_busy_status() {
            return problem(StatusKind::Note, busy);
        }
        if self.dashboard.pending_delete_folders().is_some() {
            return problem(StatusKind::Note, "Answer the delete question first");
        }
        if self.curseforge_mark.is_some() {
            return problem(StatusKind::Note, "Answer the CurseForge question first");
        }
        if self.effective_addon_dir.is_none() {
            return problem(
                StatusKind::Problem,
                "LemonUp doesn't know your AddOns folder yet",
            );
        }
        let needs_key = self
            .search_pane
            .marks
            .items()
            .iter()
            .any(|addon| addon.known.is_none());
        if needs_key && self.wago_api_key.is_none() {
            return problem(
                StatusKind::Problem,
                "Wago.io installs need your Wago.io key",
            );
        }
        let reinstalls: Vec<String> = self
            .search_pane
            .marks
            .items()
            .iter()
            .filter(|addon| self.marked_reinstall(addon))
            .map(|addon| addon.id().to_string())
            .collect();
        vec![AppAction::SetSearchPaneState(
            self.search_pane.start_batch(&reinstalls),
        )]
    }

    /// Esc while the marked addons install: the one installing now finishes,
    /// then the run stops.
    pub(super) fn stop_batch_actions(&self) -> Vec<AppAction> {
        let Some(batch) = &self.search_pane.batch else {
            return vec![];
        };
        if batch.stopping() {
            return vec![];
        }
        let mut actions = vec![AppAction::SetSearchPaneState(self.search_pane.stop_batch())];
        if let Some(current) = batch.current() {
            actions.push(AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Note,
                DetailMode::Search,
                &format!("Stopping after {}", current.name()),
            )));
        }
        actions
    }

    /// The pane once the run's current addon failed with `error`.
    pub(super) fn batch_failed_pane(
        &self,
        error: &SourceError,
        provider: &str,
        github_token: Option<GithubTokenSource>,
    ) -> SearchPaneState {
        // A rate limit names when it ends, as a single install's failure does.
        let advice = rate_limited_advice(
            error.kind,
            provider,
            error.retry_at,
            github_token,
            time::OffsetDateTime::now_utc(),
        )
        .unwrap_or_else(|| {
            install_error_advice(error.kind, provider, error.clash.as_deref(), github_token)
        });
        let mut pane = self.search_pane.clone();
        let Some(batch) = pane.batch.as_mut() else {
            return pane;
        };
        // Known addons install from GitHub, the rest from Wago.io.
        let from_github = batch.current().is_some_and(|addon| addon.known.is_some());
        batch.failed(advice);
        match failure_reach(error.kind) {
            FailureReach::ThisOne => {}
            FailureReach::SameSource => {
                batch.drop_queued(|addon| addon.known.is_some() == from_github);
            }
            FailureReach::All => batch.stop(),
        }
        pane.install_state = SearchInstallState::Idle;
        pane
    }

    /// Moves the run on: starts the next marked addon once nothing installs
    /// or asks, and shows how it went once it is over.
    pub(super) fn install_batch_actions(&self) -> Vec<AppAction> {
        let Some(batch) = &self.search_pane.batch else {
            return vec![];
        };
        // The CurseForge question about the addon that just installed is
        // answered first, even when it was the last one.
        if self.curseforge_mark.is_some() {
            return vec![];
        }
        if batch.is_over() {
            let summary = batch.summary();
            let all = summary.all_well();
            let installed = summary.installed.len();
            let kept_all = all && installed == 0;
            let text = if kept_all {
                if summary.skipped.len() == 1 {
                    "Kept your copy".to_string()
                } else {
                    "Kept your copies".to_string()
                }
            } else if installed == summary.total {
                format!("Installed {installed} addon{}", plural(installed))
            } else {
                format!(
                    "Installed {installed} of {} addon{}",
                    summary.total,
                    plural(summary.total)
                )
            };
            return vec![
                AppAction::SetSearchPaneState(self.search_pane.finish_batch()),
                AppAction::SetStatus(self.dashboard_status_for(
                    if kept_all {
                        StatusKind::Note
                    } else if all {
                        StatusKind::Done
                    } else {
                        StatusKind::Problem
                    },
                    DetailMode::Search,
                    &text,
                )),
            ];
        }
        if batch.current().is_some()
            || self.pending_wago_install_confirmation.is_some()
            || self.install_busy_status().is_some()
            || self.dashboard.pending_delete_folders().is_some()
        {
            return vec![];
        }
        let mut pane = self.search_pane.clone();
        let Some(addon) = pane.batch.as_mut().and_then(|batch| batch.start_next()) else {
            return vec![];
        };
        let reinstall = pane.batch.as_ref().is_some_and(|batch| {
            batch
                .rows()
                .iter()
                .any(|row| row.id == addon.id() && row.reinstall)
        });
        let Some(addon_dir) = self.effective_addon_dir.clone() else {
            return vec![AppAction::SetSearchPaneState(pane.batch_failed(
                "LemonUp doesn't know your AddOns folder yet.".to_string(),
                true,
            ))];
        };
        let working = |text: String| {
            AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Working,
                DetailMode::Search,
                &text,
            ))
        };
        match &addon.known {
            Some(known) => {
                let Some(request) = known_direct_request(known) else {
                    return vec![AppAction::SetSearchPaneState(pane.batch_failed(
                        "Only on CurseForge. LemonUp can't install it.".to_string(),
                        false,
                    ))];
                };
                let status = format!(
                    "Installing {} from {}",
                    addon.name(),
                    request.provider.label()
                );
                vec![
                    AppAction::SetSearchPaneState(pane.start_direct_install(request.clone())),
                    AppAction::SetDirectInstallInProgress(true),
                    working(status),
                    AppAction::StartDirectInstall {
                        addon_dir,
                        request,
                        replace_folders: Vec::new(),
                    },
                ]
            }
            None => {
                let Some(api_key) = self.wago_api_key.clone() else {
                    return vec![AppAction::SetSearchPaneState(pane.batch_failed(
                        "Wago.io installs need your Wago.io key.".to_string(),
                        false,
                    ))];
                };
                vec![
                    AppAction::SetSearchPaneState(pane.start_install_check(&addon.result)),
                    AppAction::SetWagoInstallInProgress(true),
                    AppAction::StartWagoInstall {
                        addon_dir,
                        api_key,
                        request: PendingWagoInstallRequest {
                            target: addon.id().to_string(),
                            source: WagoInstallSource::SearchResult,
                        },
                        replace_folders: None,
                    },
                    working(format!(
                        "{} {} from Wago.io",
                        if reinstall {
                            "Reinstalling"
                        } else {
                            "Installing"
                        },
                        addon.name()
                    )),
                ]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addon(id: &str) -> MarkedAddon {
        MarkedAddon {
            result: WagoSearchResult {
                id: id.to_string(),
                display_name: id.to_uppercase(),
                summary: None,
                owner: None,
                authors: Vec::new(),
                website_url: None,
                download_count: None,
                version: None,
            },
            known: None,
        }
    }

    #[test]
    fn toggling_marks_and_unmarks_in_the_order_marked() {
        let mut marks = InstallMarks::default();
        marks.toggle(addon("b"));
        marks.toggle(addon("a"));
        marks.toggle(addon("c"));
        marks.toggle(addon("a"));
        let ids: Vec<&str> = marks.items().iter().map(MarkedAddon::id).collect();
        assert_eq!(ids, ["b", "c"]);
        assert!(marks.contains("c"));
        assert!(!marks.contains("a"));
    }

    #[test]
    fn a_batch_runs_one_at_a_time_and_counts_each_outcome() {
        let mut marks = InstallMarks::default();
        for id in ["a", "b", "c", "d"] {
            marks.toggle(addon(id));
        }
        let mut batch = InstallBatch::new(&marks, &[]);
        assert_eq!(
            batch.start_next().map(|item| item.name().to_string()),
            Some("A".into())
        );
        // One at a time: nothing else starts while A runs.
        assert_eq!(batch.start_next(), None);
        assert_eq!(batch.position(), 1);
        batch.installed(None);
        batch.start_next();
        assert_eq!(batch.position(), 2);
        batch.failed("No zip for this game.".to_string());
        batch.start_next();
        batch.skipped();
        assert!(!batch.is_over());
        batch.start_next();
        batch.stop();
        // Stopping lets the current one finish, then nothing more starts.
        assert!(!batch.is_over());
        batch.installed(Some("The list wasn't read again.".to_string()));
        assert!(batch.is_over());
        let summary = batch.summary();
        assert_eq!(summary.total, 4);
        assert_eq!(summary.installed, ["A", "D"]);
        assert_eq!(summary.skipped, ["C"]);
        assert_eq!(summary.failed[0].name, "B");
        assert!(summary.not_tried.is_empty());
        assert_eq!(summary.warnings, ["D: The list wasn't read again."]);
    }

    #[test]
    fn the_curseforge_answer_replaces_the_note_on_the_addon_it_asked_about() {
        let mut marks = InstallMarks::default();
        for id in ["a", "b"] {
            marks.toggle(addon(id));
        }
        let note = "CurseForge also manages it. Mark it Ignored there.".to_string();
        let state = |batch: &InstallBatch, id: &str| {
            batch
                .rows()
                .iter()
                .find(|row| row.id == id)
                .expect("row")
                .state
                .clone()
        };
        let mut batch = InstallBatch::new(&marks, &[]);
        batch.start_next();
        batch.installed(Some(note.clone()));
        // Marked: the note goes.
        batch.note_curseforge(None);
        assert_eq!(state(&batch, "a"), RunState::Installed(None));
        // Not while the next one installs: the answer isn't about it.
        batch.start_next();
        batch.note_curseforge(Some("Couldn't mark it.".to_string()));
        assert_eq!(state(&batch, "a"), RunState::Installed(None));
        assert_eq!(state(&batch, "b"), RunState::Installing);
        batch.installed(Some(note.clone()));
        batch.note_curseforge(Some("Couldn't mark it.".to_string()));
        assert_eq!(
            state(&batch, "b"),
            RunState::Installed(Some("Couldn't mark it.".to_string()))
        );
    }

    #[test]
    fn a_stopped_batch_leaves_the_rest_not_tried() {
        let mut marks = InstallMarks::default();
        for id in ["a", "b", "c"] {
            marks.toggle(addon(id));
        }
        let mut batch = InstallBatch::new(&marks, &[]);
        batch.start_next();
        batch.stop();
        batch.failed("Offline.".to_string());
        assert!(batch.is_over());
        assert_eq!(batch.start_next(), None);
        assert_eq!(batch.summary().not_tried, ["B", "C"]);
    }
}
