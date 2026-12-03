//! The Install results marked to install together, and the run that
//! installs them: their downloads run several at once, their folders change
//! one addon at a time (`crate::install_run`), and the questions about
//! replacing folders are asked once the downloads are done.
//!
//! Marks are kept apart from the results on screen, so they stay while the
//! search changes, and any list of addons the sheet shows can mark into them.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use lemonup_core::known_addons::{KnownAddon, KnownSource};

use super::direct_install::{DirectInstallProvider, known_direct_request};
use super::render_install_search::{InstalledCopy, install_error_advice, rate_limited_advice};
use super::{AddonScanOutcome, App, AppAction, AppTaskEvent, DetailMode, StatusKind};
use crate::install_run::{
    HeldInstall, HeldOutcome, InstallEvent, InstallFrom, InstallResult, InstallTarget,
    InstalledPackage, ReplaceQuestion, StopInstalls,
};
use crate::source_error::{FolderClash, SourceError, SourceErrorKind};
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
    /// Where it installs from: its known addon's source, else Wago.io.
    pub(crate) fn source(&self) -> &'static str {
        self.known
            .as_ref()
            .and_then(known_direct_request)
            .map_or("Wago.io", |request| request.provider.label())
    }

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

/// The question a downloaded addon of a run waits on: a yes replaces
/// `folders`, which are already in the AddOns folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldQuestion {
    /// The addon already there when it has a name, else the one installing.
    pub(crate) name: String,
    /// Exactly the folders a yes replaces.
    pub(crate) folders: Vec<String>,
    /// CurseForge also manages one of `folders`.
    pub(crate) curseforge: bool,
}

/// Where one addon of a run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunState {
    Waiting,
    /// Its request is out, or its package waits for the addons before it.
    Installing,
    /// Downloaded. Nothing changed for it: it waits for a yes to its
    /// question, asked once the downloads are done.
    Held(HeldQuestion),
    /// Installed, with something to say about it.
    Installed(Option<String>),
    /// A copy you said no to replacing or reinstalling.
    Kept,
    /// Didn't install: what to do about it.
    Failed(String),
    /// The run stopped before it got to this one.
    NotTried,
}

impl RunState {
    /// Whether nothing more happens to the addon in this run.
    fn settled(&self) -> bool {
        matches!(
            self,
            Self::Installed(_) | Self::Kept | Self::Failed(_) | Self::NotTried
        )
    }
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

/// What the row of an installed addon says besides Installed. The parts are
/// kept apart so that one never replaces another.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RowNotes {
    id: String,
    /// About the install itself: what its source wants said, and that the
    /// addon list wasn't read again after it.
    own: Vec<String>,
    /// About CurseForge also managing it.
    curseforge: Option<String>,
}

/// Installing the marked addons: the downloads first, several at once, then
/// the questions about the copies already there, one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallBatch {
    /// Every addon, in the order it was selected, and where it is.
    rows: Vec<RunRow>,
    /// The downloads are still running: the questions wait for them.
    downloading: bool,
    /// Esc asked to stop.
    stopping: bool,
    /// The addon a yes is installing now, from its kept package.
    answering: Option<String>,
    /// The id of the addon that finished last, whatever the outcome.
    last_done: Option<String>,
    /// What the rows of installed addons say besides Installed.
    notes: Vec<RowNotes>,
    /// The installed addons CurseForge also manages, by id, and their folders.
    curseforge: Vec<(String, Vec<String>)>,
    /// The CurseForge question about them was asked, or didn't need asking.
    curseforge_asked: bool,
    /// An addon installed but the addon list couldn't be read again after it.
    unrefreshed: bool,
}

impl InstallBatch {
    /// A run of the marked addons. Those with an id in `reinstalls` are
    /// already in the addon list and install again over your copy.
    pub(crate) fn new(marks: &InstallMarks, reinstalls: &[String]) -> Self {
        Self {
            downloading: true,
            stopping: false,
            answering: None,
            last_done: None,
            notes: Vec::new(),
            curseforge: Vec::new(),
            curseforge_asked: false,
            unrefreshed: false,
            rows: marks
                .items()
                .iter()
                .map(|addon| RunRow {
                    id: addon.id().to_string(),
                    name: addon.name().to_string(),
                    source: addon.source(),
                    reinstall: reinstalls.iter().any(|id| id == addon.id()),
                    state: RunState::Waiting,
                })
                .collect(),
        }
    }

    /// Every addon of the run and where it is.
    pub(crate) fn rows(&self) -> &[RunRow] {
        &self.rows
    }

    fn row(&self, id: &str) -> Option<&RunRow> {
        self.rows.iter().find(|row| row.id == id)
    }

    fn set_state(&mut self, id: &str, state: RunState) {
        if state.settled() {
            self.last_done = Some(id.to_string());
        }
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.state = state;
        }
    }

    pub(crate) fn total(&self) -> usize {
        self.rows.len()
    }

    fn settled(&self) -> usize {
        self.rows.iter().filter(|row| row.state.settled()).count()
    }

    /// Which addon of the run the screen counts: the ones that are done,
    /// plus one, as an update counts.
    pub(crate) fn shown_position(&self) -> usize {
        (self.settled() + 1).min(self.total().max(1))
    }

    pub(crate) fn downloading(&self) -> bool {
        self.downloading
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopping
    }

    /// The addon whose question is open: the first one held, once the
    /// downloads are done and no yes is installing.
    pub(crate) fn asking(&self) -> Option<(&RunRow, &HeldQuestion)> {
        if self.downloading || self.answering.is_some() {
            return None;
        }
        self.rows.iter().find_map(|row| match &row.state {
            RunState::Held(question) => Some((row, question)),
            _ => None,
        })
    }

    /// The addon the screen is about: the one asked about, else the first
    /// one installing, else the one that finished last.
    pub(crate) fn focus_id(&self) -> Option<&str> {
        self.asking()
            .map(|(row, _)| row.id.as_str())
            .or(self.answering.as_deref())
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|row| matches!(row.state, RunState::Installing))
                    .map(|row| row.id.as_str())
            })
            .or(self.last_done.as_deref())
    }

    /// The request for an addon went out.
    pub(crate) fn started(&mut self, id: &str) {
        if self
            .row(id)
            .is_some_and(|row| matches!(row.state, RunState::Waiting))
        {
            self.set_state(id, RunState::Installing);
        }
    }

    /// The notes of the row of `id`, made when it has none yet.
    fn notes_of(&mut self, id: &str) -> &mut RowNotes {
        let at = match self.notes.iter().position(|notes| notes.id == id) {
            Some(at) => at,
            None => {
                self.notes.push(RowNotes {
                    id: id.to_string(),
                    ..RowNotes::default()
                });
                self.notes.len() - 1
            }
        };
        &mut self.notes[at]
    }

    /// Puts the notes of `id` on its row: what its install has to say, then
    /// CurseForge's part.
    fn show_notes(&mut self, id: &str) {
        let notes = self.notes_of(id);
        let parts: Vec<&str> = notes
            .own
            .iter()
            .map(String::as_str)
            .chain(notes.curseforge.as_deref())
            .collect();
        let note = (!parts.is_empty()).then(|| parts.join(" "));
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id)
            && matches!(row.state, RunState::Installed(_))
        {
            row.state = RunState::Installed(note);
        }
    }

    /// An addon is installed. `warning` is what its source wants said about
    /// the install. `curseforge` are its folders when CurseForge also manages
    /// one of them, asked about once the run is done.
    pub(crate) fn installed(
        &mut self,
        id: &str,
        warning: Option<String>,
        curseforge: Option<Vec<String>>,
    ) {
        self.set_state(id, RunState::Installed(None));
        let notes = self.notes_of(id);
        notes.own = warning.into_iter().collect();
        notes.curseforge = curseforge
            .is_some()
            .then(|| CURSEFORGE_ALSO_MANAGES.to_string());
        self.show_notes(id);
        if let Some(folders) = curseforge {
            self.curseforge.push((id.to_string(), folders));
        }
        if self.answering.as_deref() == Some(id) {
            self.answering = None;
        }
    }

    /// An addon is downloaded and waits for a yes to `question`. Also the
    /// answer to a yes that found other folders in the way: it asks again.
    pub(crate) fn held(&mut self, id: &str, question: HeldQuestion) {
        self.set_state(id, RunState::Held(question));
        if self.answering.as_deref() == Some(id) {
            self.answering = None;
        }
    }

    /// An addon didn't install.
    pub(crate) fn failed(&mut self, id: &str, advice: String) {
        self.set_state(id, RunState::Failed(advice));
        if self.answering.as_deref() == Some(id) {
            self.answering = None;
        }
    }

    /// The run never asked for an addon.
    pub(crate) fn not_tried(&mut self, id: &str) {
        self.set_state(id, RunState::NotTried);
    }

    /// You said no to replacing your copy of the addon asked about.
    pub(crate) fn kept(&mut self, id: &str) {
        self.set_state(id, RunState::Kept);
    }

    /// You said yes: the addon asked about installs from its kept package.
    pub(crate) fn answering(&mut self, id: &str) {
        self.answering = Some(id.to_string());
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.state = RunState::Installing;
        }
    }

    /// The downloads are done. Whatever the run never reported is left
    /// untried.
    pub(crate) fn downloads_done(&mut self) {
        self.downloading = false;
        for row in &mut self.rows {
            if matches!(row.state, RunState::Waiting | RunState::Installing) {
                row.state = RunState::NotTried;
            }
        }
    }

    /// Nothing more starts, and nothing more is asked.
    pub(crate) fn stop(&mut self) {
        self.stopping = true;
    }

    /// The addon list couldn't be read again after an install: the run stops,
    /// and the row of the addon that installed last says so. `after` is that
    /// addon when the caller knows it.
    pub(crate) fn list_not_read(&mut self, after: Option<&str>, warning: String) {
        self.unrefreshed = true;
        self.stopping = true;
        let installed = |batch: &Self, id: &str| {
            batch
                .row(id)
                .is_some_and(|row| matches!(row.state, RunState::Installed(_)))
        };
        let last = after
            .map(str::to_string)
            .filter(|id| installed(self, id))
            .or_else(|| self.last_done.clone().filter(|id| installed(self, id)))
            .or_else(|| {
                self.rows
                    .iter()
                    .rev()
                    .find(|row| matches!(row.state, RunState::Installed(_)))
                    .map(|row| row.id.clone())
            });
        if let Some(id) = last {
            self.notes_of(&id).own.push(warning);
            self.show_notes(&id);
        }
    }

    /// The addons still held whose question offers to replace one of
    /// `folders`, each with the folders of its question among them. Folder
    /// names are compared without case, as Windows and macOS do.
    pub(crate) fn held_over(&self, folders: &[String]) -> Vec<(String, Vec<String>)> {
        self.rows
            .iter()
            .filter_map(|row| match &row.state {
                RunState::Held(question) => {
                    let named: Vec<String> = question
                        .folders
                        .iter()
                        .filter(|named| {
                            folders
                                .iter()
                                .any(|folder| folder.to_lowercase() == named.to_lowercase())
                        })
                        .cloned()
                        .collect();
                    (!named.is_empty()).then(|| (row.id.clone(), named))
                }
                _ => None,
            })
            .collect()
    }

    /// The addons still held, which a stopped run no longer asks about:
    /// they are left untried. Returns their ids, to drop their packages.
    pub(crate) fn leave_held(&mut self) -> Vec<String> {
        let mut left = Vec::new();
        for row in &mut self.rows {
            if matches!(row.state, RunState::Held(_)) {
                row.state = RunState::NotTried;
                left.push(row.id.clone());
            }
        }
        left
    }

    /// Whether the downloads are done and every addon is settled: nothing
    /// installs, nothing waits on a question.
    pub(crate) fn is_over(&self) -> bool {
        !self.downloading && self.answering.is_none() && self.settled() == self.total()
    }

    /// The folders to ask CurseForge's question about, once: those of the
    /// installed addons it also manages.
    pub(crate) fn curseforge_to_ask(&self) -> Option<Vec<String>> {
        if self.curseforge_asked || self.curseforge.is_empty() {
            return None;
        }
        Some(
            self.curseforge
                .iter()
                .flat_map(|(_, folders)| folders.iter().cloned())
                .collect(),
        )
    }

    /// The CurseForge question was asked, or can't be: `extra` is what to
    /// add on the rows of the addons it is about.
    pub(crate) fn curseforge_asked(&mut self, extra: Option<&str>) {
        self.curseforge_asked = true;
        let Some(extra) = extra else {
            return;
        };
        let ids: Vec<String> = self.curseforge.iter().map(|(id, _)| id.clone()).collect();
        for id in ids {
            if let Some(note) = &mut self.notes_of(&id).curseforge {
                note.push(' ');
                note.push_str(extra);
            }
            self.show_notes(&id);
        }
    }

    /// What the answer to the CurseForge question says on the rows of the
    /// addons it asked about: `None` once they're marked, else why not.
    /// What else those rows say stays.
    pub(crate) fn note_curseforge(&mut self, problem: Option<String>) {
        if !self.curseforge_asked {
            return;
        }
        let ids: Vec<String> = self.curseforge.iter().map(|(id, _)| id.clone()).collect();
        for id in ids {
            self.notes_of(&id).curseforge = problem.clone();
            self.show_notes(&id);
        }
    }

    /// How the run went. The addons it never got to are "not tried".
    pub(crate) fn summary(&self) -> BatchSummary {
        let rows: Vec<RunRow> = self
            .rows
            .iter()
            .cloned()
            .map(|mut row| {
                if !row.state.settled() {
                    row.state = RunState::NotTried;
                }
                row
            })
            .collect();
        let mut summary = BatchSummary {
            total: rows.len(),
            unrefreshed: self.unrefreshed,
            ..BatchSummary::default()
        };
        for row in &rows {
            match &row.state {
                RunState::Installed(warning) => {
                    summary.installed.push(row.name.clone());
                    if let Some(warning) = warning {
                        summary.warnings.push(format!("{}: {warning}", row.name));
                    }
                }
                RunState::Kept => summary.skipped.push(row.name.clone()),
                RunState::Failed(advice) => summary.failed.push(BatchFailure {
                    name: row.name.clone(),
                    advice: advice.clone(),
                }),
                _ => summary.not_tried.push(row.name.clone()),
            }
        }
        summary.rows = rows;
        summary
    }

    /// The ids of the addons that installed or were skipped: they are
    /// unmarked, so what is left marked is what enter tries again.
    pub(crate) fn settled_ids(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| matches!(row.state, RunState::Installed(_) | RunState::Kept))
            .map(|row| row.id.clone())
            .collect()
    }
}

/// Installs held for a yes, on their way from the install task to the app.
/// Clones share one list: the first `take` gets the installs, and dropping
/// the last clone removes their kept packages.
#[derive(Clone, Default)]
pub(crate) struct HeldInstalls(Arc<Mutex<Vec<HeldInstall>>>);

impl HeldInstalls {
    pub(crate) fn new(installs: Vec<HeldInstall>) -> Self {
        Self(Arc::new(Mutex::new(installs)))
    }

    fn take(&self) -> Vec<HeldInstall> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl PartialEq for HeldInstalls {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for HeldInstalls {}

impl std::fmt::Debug for HeldInstalls {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        write!(formatter, "HeldInstalls({})", held.len())
    }
}

/// The addon list read again after installs, or why it couldn't be.
pub(crate) type ListReadAgain = Option<Result<AddonScanOutcome, String>>;

/// What the install task sends once the downloads of a run are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallRunEnded {
    /// The installs that wait for a yes, with their packages kept.
    pub(crate) held: HeldInstalls,
    /// `None` when nothing installed.
    pub(crate) list: ListReadAgain,
    /// Why the task stopped, when it did not run to its end.
    pub(crate) crashed: Option<String>,
}

/// What a yes to a held install's question did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeldInstallResult {
    Installed(InstalledPackage),
    /// Other folders are in the way now: asked again, the package kept.
    AsksAgain(ReplaceQuestion, HeldInstalls),
    Failed(SourceError),
}

/// What a run does besides changing what the Install sheet shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallRunAction {
    /// Starts the downloads of `targets`.
    Start {
        addon_dir: PathBuf,
        wago_api_key: Option<String>,
        targets: Vec<InstallTarget>,
    },
    /// Esc: drops the downloads still running.
    Stop,
    /// Keeps the held installs for their questions.
    Keep(HeldInstalls),
    /// A yes: installs the held addon from its kept package.
    InstallHeld { id: String },
    /// Drops the kept packages of these addons. Nothing changes for them.
    Drop(Vec<String>),
    /// The run is over: nothing of it is kept.
    End,
}

/// A run's downloads, and the packages it keeps for its questions.
pub(super) struct InstallRunHandle {
    /// The AddOns folder the run installs into.
    addon_dir: PathBuf,
    /// Asks the downloads to stop, while they run.
    stop: Option<StopInstalls>,
    held: Vec<HeldInstall>,
}

#[cfg(test)]
impl InstallRunHandle {
    /// A run whose downloads a test answers for.
    pub(super) fn for_tests(addon_dir: PathBuf) -> Self {
        Self {
            addon_dir,
            stop: None,
            held: Vec::new(),
        }
    }

    /// The addons whose packages the run keeps.
    pub(super) fn held_ids(&self) -> Vec<&str> {
        self.held
            .iter()
            .map(|install| install.id.as_str())
            .collect()
    }
}

/// Where a marked addon installs from. `None` for a known addon that is
/// only on CurseForge.
fn install_target(addon: &MarkedAddon) -> Option<InstallTarget> {
    let from = match &addon.known {
        Some(known) => {
            let request = known_direct_request(known)?;
            let target = request.target;
            match request.provider {
                DirectInstallProvider::Github => InstallFrom::Github { target },
                DirectInstallProvider::Wowinterface => InstallFrom::Wowinterface { target },
                DirectInstallProvider::Tukui => InstallFrom::Tukui { target },
            }
        }
        None => InstallFrom::Wago {
            target: addon.id().to_string(),
        },
    };
    Some(InstallTarget {
        id: addon.id().to_string(),
        from,
    })
}

const CURSEFORGE_ALSO_MANAGES: &str = "CurseForge also manages it. Mark it Ignored there.";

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

    /// Enter with addons marked: their downloads start, several at once.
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
        let Some(addon_dir) = self.effective_addon_dir.clone() else {
            return problem(
                StatusKind::Problem,
                "LemonUp doesn't know your AddOns folder yet",
            );
        };
        let marks = self.search_pane.marks.items();
        let needs_key = marks.iter().any(|addon| addon.known.is_none());
        if needs_key && self.wago_api_key.is_none() {
            return problem(
                StatusKind::Problem,
                "Wago.io installs need your Wago.io key",
            );
        }
        let reinstalls: Vec<String> = marks
            .iter()
            .filter(|addon| self.marked_reinstall(addon))
            .map(|addon| addon.id().to_string())
            .collect();
        let mut pane = self.search_pane.start_batch(&reinstalls);
        let mut targets = Vec::new();
        for addon in marks {
            match install_target(addon) {
                Some(target) => targets.push(target),
                None => {
                    if let Some(batch) = pane.batch.as_mut() {
                        batch.failed(
                            addon.id(),
                            "Only on CurseForge. LemonUp can't install it.".to_string(),
                        );
                    }
                }
            }
        }
        let status = self.install_run_status(&pane);
        vec![
            AppAction::SetSearchPaneState(pane),
            AppAction::InstallRun(InstallRunAction::Start {
                addon_dir,
                wago_api_key: self.wago_api_key.clone(),
                targets,
            }),
            status,
        ]
    }

    /// The status line while `pane`'s run downloads: `Installing 2 of 5`, or
    /// that it is stopping once esc asked.
    fn install_run_status(&self, pane: &super::SearchPaneState) -> AppAction {
        if pane.batch.as_ref().is_some_and(|batch| batch.stopping()) {
            return self.stopping_status();
        }
        let text = pane.batch.as_ref().map_or_else(String::new, |batch| {
            format!("Installing {} of {}", batch.shown_position(), batch.total())
        });
        AppAction::SetStatus(self.dashboard_status_for(
            StatusKind::Working,
            DetailMode::Search,
            &text,
        ))
    }

    fn stopping_status(&self) -> AppAction {
        AppAction::SetStatus(self.dashboard_status_for(
            StatusKind::Note,
            DetailMode::Search,
            "Stopping",
        ))
    }

    /// Esc while the marked addons install: the downloads still running are
    /// dropped, and what isn't installed yet is left untried.
    pub(super) fn stop_batch_actions(&self) -> Vec<AppAction> {
        let Some(batch) = &self.search_pane.batch else {
            return vec![];
        };
        if batch.stopping() {
            return vec![];
        }
        vec![
            AppAction::SetSearchPaneState(self.search_pane.with_batch(InstallBatch::stop)),
            AppAction::InstallRun(InstallRunAction::Stop),
            self.stopping_status(),
        ]
    }

    /// What a failed install of a run says to do, from `provider`.
    fn run_failure_advice(&self, error: &SourceError, provider: &'static str) -> String {
        let github_token = (provider == "GitHub")
            .then(crate::github::github_token_source)
            .flatten();
        // A rate limit names when it ends, as a single install's failure does.
        rate_limited_advice(
            error.kind,
            provider,
            error.retry_at,
            github_token,
            time::OffsetDateTime::now_utc(),
        )
        .unwrap_or_else(|| {
            install_error_advice(error.kind, provider, error.clash.as_deref(), github_token)
        })
    }

    /// An installed addon's folders, when CurseForge also manages one of
    /// them.
    fn run_curseforge_folders(&self, folders: &[String]) -> Option<Vec<String>> {
        self.curseforge_now()
            .manages_any(folders.iter().map(String::as_str))
            .then(|| folders.to_vec())
    }

    /// The list read again after an install, as the actions that show it,
    /// or the run stopped with the reason on a row when it couldn't be.
    fn run_list_actions(
        &self,
        pane: &mut super::SearchPaneState,
        after: Option<&str>,
        list: ListReadAgain,
    ) -> Vec<AppAction> {
        match list {
            None => Vec::new(),
            Some(Ok(sync)) => vec![
                AppAction::ReplaceDashboardAddons(sync.addons),
                AppAction::SetDashboardDriftReport(Some(sync.drift_report)),
                AppAction::CompleteAddonScan {
                    path: sync.path,
                    summary: sync.summary,
                },
            ],
            Some(Err(reason)) => {
                tracing::warn!(%reason, "could not read the AddOns folder after an install run");
                if let Some(batch) = pane.batch.as_mut() {
                    batch.list_not_read(after, super::unrefreshed_text(&reason));
                }
                Vec::new()
            }
        }
    }

    /// The actions that leave the held addons of a stopped run untried.
    fn leave_held_actions(pane: &mut super::SearchPaneState) -> Vec<AppAction> {
        let Some(batch) = pane.batch.as_mut().filter(|batch| batch.stopping()) else {
            return Vec::new();
        };
        let left = batch.leave_held();
        if left.is_empty() {
            Vec::new()
        } else {
            vec![AppAction::InstallRun(InstallRunAction::Drop(left))]
        }
    }

    /// What the install task reported about a run.
    pub(super) fn install_run_event_actions(&self, event: AppTaskEvent) -> Vec<AppAction> {
        let mut pane = self.search_pane.clone();
        let Some(batch) = pane.batch.as_mut() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        match event {
            AppTaskEvent::InstallRunStep(InstallEvent::Started { id }) => batch.started(&id),
            AppTaskEvent::InstallRunStep(InstallEvent::Finished { id, result }) => {
                let provider = batch.row(&id).map_or("Wago.io", |row| row.source);
                match result {
                    InstallResult::Installed(installed) => {
                        let folders = self.run_curseforge_folders(&installed.folders);
                        batch.installed(&id, installed.warning.clone(), folders);
                    }
                    InstallResult::Held(question) => {
                        let curseforge = self
                            .curseforge_now()
                            .manages_any(question.folders.iter().map(String::as_str));
                        batch.held(
                            &id,
                            HeldQuestion {
                                name: question.name,
                                folders: question.folders,
                                curseforge,
                            },
                        );
                    }
                    InstallResult::Failed(error) => {
                        batch.failed(&id, self.run_failure_advice(&error, provider));
                    }
                    InstallResult::NotTried => batch.not_tried(&id),
                }
            }
            AppTaskEvent::InstallRunEnded(ended) => {
                batch.downloads_done();
                if let Some(reason) = ended.crashed {
                    tracing::warn!(%reason, "the install run stopped unexpectedly");
                    batch.stop();
                }
                actions.push(AppAction::InstallRun(InstallRunAction::Keep(ended.held)));
                actions.extend(self.run_list_actions(&mut pane, None, ended.list));
                actions.extend(Self::leave_held_actions(&mut pane));
            }
            AppTaskEvent::HeldInstallFinished { id, result, list } => {
                let provider = batch.row(&id).map_or("Wago.io", |row| row.source);
                match result {
                    HeldInstallResult::Installed(installed) => {
                        let folders = self.run_curseforge_folders(&installed.folders);
                        batch.installed(&id, installed.warning.clone(), folders);
                        // Its folders belong to it now. A question that offers to
                        // replace one of them is no longer true, and a yes would be
                        // refused: say so without asking.
                        let taken = batch.held_over(&installed.folders);
                        for (held_id, folders) in &taken {
                            let provider = batch.row(held_id).map_or("Wago.io", |row| row.source);
                            let error = SourceError::folders(
                                SourceErrorKind::FoldersOfLinkedAddon,
                                "an addon installed in this run owns the folder now",
                                FolderClash {
                                    linked: folders
                                        .iter()
                                        .map(|folder| (folder.clone(), installed.name.clone()))
                                        .collect(),
                                    ..FolderClash::default()
                                },
                            );
                            batch.failed(held_id, self.run_failure_advice(&error, provider));
                        }
                        if !taken.is_empty() {
                            actions.push(AppAction::InstallRun(InstallRunAction::Drop(
                                taken.into_iter().map(|(held_id, _)| held_id).collect(),
                            )));
                        }
                    }
                    HeldInstallResult::AsksAgain(question, held) => {
                        let curseforge = self
                            .curseforge_now()
                            .manages_any(question.folders.iter().map(String::as_str));
                        batch.held(
                            &id,
                            HeldQuestion {
                                name: question.name,
                                folders: question.folders,
                                curseforge,
                            },
                        );
                        actions.push(AppAction::InstallRun(InstallRunAction::Keep(held)));
                    }
                    HeldInstallResult::Failed(error) => {
                        batch.failed(&id, self.run_failure_advice(&error, provider));
                    }
                }
                actions.extend(self.run_list_actions(&mut pane, Some(&id), list));
                actions.extend(Self::leave_held_actions(&mut pane));
            }
            _ => return Vec::new(),
        }
        let status = pane.batch.as_ref().and_then(|batch| {
            if batch.downloading() {
                Some(self.install_run_status(&pane))
            } else {
                // A question is open now: nothing is installing.
                batch.asking().map(|(row, _)| {
                    AppAction::SetStatus(self.dashboard_status_for(
                        StatusKind::Quiet,
                        DetailMode::Search,
                        asked_status(row),
                    ))
                })
            }
        });
        actions.insert(0, AppAction::SetSearchPaneState(pane));
        actions.extend(status);
        actions
    }

    /// The addon with `id` and its question, when it is the one asked about
    /// now: an answer to any other question does nothing.
    fn run_asking(&self, id: &str) -> Option<(&RunRow, &HeldQuestion)> {
        self.search_pane
            .batch
            .as_ref()
            .and_then(|batch| batch.asking())
            .filter(|(row, _)| row.id == id)
    }

    /// `y` to the question about an addon of the run: it installs from its
    /// kept package, replacing the folders the question named.
    pub(super) fn install_run_replace_actions(&self, id: &str) -> Vec<AppAction> {
        let Some((row, _)) = self.run_asking(id) else {
            return vec![];
        };
        let id = id.to_string();
        // Only an addon already linked reinstalls; a copy that isn't linked
        // is replaced by an install.
        let verb = if row.reinstall {
            "Reinstalling"
        } else {
            "Installing"
        };
        vec![
            AppAction::SetSearchPaneState(
                self.search_pane.with_batch(|batch| batch.answering(&id)),
            ),
            AppAction::InstallRun(InstallRunAction::InstallHeld { id }),
            AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Working,
                DetailMode::Search,
                &format!("{verb} {} from {}", row.name, row.source),
            )),
        ]
    }

    /// A no to it: your copy stays, and its package goes.
    pub(super) fn install_run_keep_actions(&self, id: &str) -> Vec<AppAction> {
        if self.run_asking(id).is_none() {
            return vec![];
        }
        let id = id.to_string();
        let pane = self.search_pane.with_batch(|batch| batch.kept(&id));
        // The next question opens right away, when another addon waits for one.
        let status = pane
            .batch
            .as_ref()
            .and_then(|batch| batch.asking())
            .map_or("replace question closed", |(row, _)| asked_status(row));
        vec![
            AppAction::SetSearchPaneState(pane),
            AppAction::InstallRun(InstallRunAction::Drop(vec![id])),
            AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Quiet,
                DetailMode::Search,
                status,
            )),
        ]
    }

    pub(super) fn apply_install_run(&mut self, action: InstallRunAction) {
        match action {
            InstallRunAction::Start {
                addon_dir,
                wago_api_key,
                targets,
            } => {
                let (stop, stop_asked) = StopInstalls::new();
                self.install_run = Some(InstallRunHandle {
                    addon_dir: addon_dir.clone(),
                    stop: Some(stop),
                    held: Vec::new(),
                });
                let sender = self.task_events_tx.clone();
                let state_db_file = self.state_db_file.clone();
                tokio::spawn(async move {
                    let events = sender.clone();
                    let run = {
                        let state_db_file = state_db_file.clone();
                        let addon_dir = addon_dir.clone();
                        tokio::spawn(async move {
                            run_install_run_task(
                                &state_db_file,
                                &addon_dir,
                                &targets,
                                wago_api_key,
                                stop_asked,
                                move |event| {
                                    let _ = events.send(AppTaskEvent::InstallRunStep(event));
                                },
                            )
                            .await
                        })
                    };
                    let ended = run_task_end(run, &state_db_file, &addon_dir).await;
                    let _ = sender.send(AppTaskEvent::InstallRunEnded(ended));
                });
            }
            InstallRunAction::Stop => {
                if let Some(stop) = self.install_run.as_mut().and_then(|run| run.stop.take()) {
                    stop.stop();
                }
            }
            InstallRunAction::Keep(held) => match self.install_run.as_mut() {
                Some(run) => {
                    run.stop = None;
                    run.held.extend(held.take());
                }
                None => {
                    for install in held.take() {
                        install.discard();
                    }
                }
            },
            InstallRunAction::Drop(ids) => {
                if let Some(run) = self.install_run.as_mut() {
                    let (dropped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut run.held)
                        .into_iter()
                        .partition(|install| ids.contains(&install.id));
                    run.held = kept;
                    for install in dropped {
                        install.discard();
                    }
                }
            }
            InstallRunAction::InstallHeld { id } => {
                let sender = self.task_events_tx.clone();
                let held = self.install_run.as_mut().and_then(|run| {
                    let at = run.held.iter().position(|install| install.id == id)?;
                    Some((run.held.remove(at), run.addon_dir.clone()))
                });
                let Some((install, addon_dir)) = held else {
                    let _ = sender.send(AppTaskEvent::HeldInstallFinished {
                        id,
                        result: HeldInstallResult::Failed("its package is gone".into()),
                        list: None,
                    });
                    return;
                };
                let state_db_file = self.state_db_file.clone();
                tokio::spawn(async move {
                    let (result, list) = tokio::task::spawn_blocking(move || {
                        install_held(&state_db_file, &addon_dir, install)
                    })
                    .await
                    .unwrap_or_else(|error| {
                        (HeldInstallResult::Failed(error.to_string().into()), None)
                    });
                    let _ = sender.send(AppTaskEvent::HeldInstallFinished { id, result, list });
                });
            }
            InstallRunAction::End => {
                if let Some(run) = self.install_run.take() {
                    for install in run.held {
                        install.discard();
                    }
                }
            }
        }
    }

    /// Moves the run on once its downloads and questions are done: asks
    /// CurseForge's question about what installed, once, then shows how the
    /// run went.
    pub(super) fn install_batch_actions(&self) -> Vec<AppAction> {
        let Some(batch) = &self.search_pane.batch else {
            return vec![];
        };
        if !batch.is_over() {
            return vec![];
        }
        // The CurseForge question about what installed is answered first.
        if self.curseforge_mark.is_some() {
            return vec![];
        }
        if let Some(folders) = batch.curseforge_to_ask() {
            let (extra, mut actions) = self.curseforge_follow_up(folders);
            actions.insert(
                0,
                AppAction::SetSearchPaneState(
                    self.search_pane
                        .with_batch(|batch| batch.curseforge_asked(extra)),
                ),
            );
            return actions;
        }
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
        vec![
            AppAction::SetSearchPaneState(self.search_pane.finish_batch()),
            AppAction::InstallRun(InstallRunAction::End),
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
        ]
    }
}

/// What the status bar says while the question about `row` is open, as a
/// single install says it.
fn asked_status(row: &RunRow) -> &'static str {
    if row.reinstall {
        "asked to reinstall"
    } else {
        "asked to replace"
    }
}

/// The downloads of a run and the installs that need no question, then the
/// addon list read again when something installed.
async fn run_install_run_task(
    state_db_file: &std::path::Path,
    addon_dir: &std::path::Path,
    targets: &[InstallTarget],
    wago_api_key: Option<String>,
    stop: crate::install_run::StopAsked,
    mut on_event: impl FnMut(InstallEvent),
) -> InstallRunEnded {
    // The game may have been patched to a version LemonUp has no rules for while Install
    // was open: every addon fails with that before a source is asked.
    let opened = lemonup_core::refuse_unknown_game_version(addon_dir).and_then(|()| {
        lemonup_core::StateDatabase::open(state_db_file).map_err(|error| error.to_string())
    });
    let mut database = match opened {
        Ok(database) => database,
        Err(error) => {
            let error = SourceError::from(error);
            for target in targets {
                on_event(InstallEvent::Finished {
                    id: target.id.clone(),
                    result: InstallResult::Failed(error.clone()),
                });
            }
            return InstallRunEnded {
                held: HeldInstalls::default(),
                list: None,
                crashed: None,
            };
        }
    };
    let mut installed = false;
    let held = crate::install_run::run_installs(
        &mut database,
        addon_dir,
        targets,
        wago_api_key.as_deref(),
        stop,
        |event| {
            installed |= matches!(
                event,
                InstallEvent::Finished {
                    result: InstallResult::Installed(_),
                    ..
                }
            );
            on_event(event);
        },
    )
    .await;
    drop(database);
    // A failed read must not look like a failed install.
    let list = installed
        .then(|| read_list_again(|| super::sync_dashboard_state(state_db_file, addon_dir)));
    InstallRunEnded {
        held: HeldInstalls::new(held),
        list,
        crashed: None,
    }
}

/// Reads the addon list again after an install. A read that panics is a list
/// that couldn't be read, never an install that failed or a run that never
/// ends.
fn read_list_again(
    read: impl FnOnce() -> Result<AddonScanOutcome, String>,
) -> Result<AddonScanOutcome, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .unwrap_or_else(|_| Err("reading the addon list stopped unexpectedly".to_string()))
}

/// How a run's task ended. A task that panicked still ends the run on
/// screen, with the list read again for what it installed before that.
async fn run_task_end(
    run: tokio::task::JoinHandle<InstallRunEnded>,
    state_db_file: &std::path::Path,
    addon_dir: &std::path::Path,
) -> InstallRunEnded {
    match run.await {
        Ok(ended) => ended,
        Err(error) => InstallRunEnded {
            held: HeldInstalls::default(),
            list: Some(read_list_again(|| {
                super::sync_dashboard_state(state_db_file, addon_dir)
            })),
            crashed: Some(error.to_string()),
        },
    }
}

/// Installs a held addon from its kept package, then reads the addon list
/// again when it installed.
fn install_held(
    state_db_file: &std::path::Path,
    addon_dir: &std::path::Path,
    install: HeldInstall,
) -> (HeldInstallResult, ListReadAgain) {
    let mut database = match lemonup_core::StateDatabase::open(state_db_file) {
        Ok(database) => database,
        Err(error) => {
            install.discard();
            return (HeldInstallResult::Failed(error.to_string().into()), None);
        }
    };
    let outcome = install.install(&mut database, addon_dir);
    drop(database);
    match outcome {
        HeldOutcome::Installed(installed) => (
            HeldInstallResult::Installed(installed),
            Some(read_list_again(|| {
                super::sync_dashboard_state(state_db_file, addon_dir)
            })),
        ),
        HeldOutcome::AsksAgain(install) => (
            HeldInstallResult::AsksAgain(
                install.question.clone(),
                HeldInstalls::new(vec![install]),
            ),
            None,
        ),
        HeldOutcome::Failed(error) => (HeldInstallResult::Failed(error), None),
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

    fn run_of(ids: &[&str]) -> InstallBatch {
        let mut marks = InstallMarks::default();
        for id in ids {
            marks.toggle(addon(id));
        }
        InstallBatch::new(&marks, &[])
    }

    fn state(batch: &InstallBatch, id: &str) -> RunState {
        batch.row(id).expect("row").state.clone()
    }

    fn question(folder: &str) -> HeldQuestion {
        HeldQuestion {
            name: folder.to_string(),
            folders: vec![folder.to_string()],
            curseforge: false,
        }
    }

    #[test]
    fn a_run_has_several_installing_at_once_and_counts_each_outcome() {
        let mut batch = run_of(&["a", "b", "c", "d"]);
        for id in ["a", "b", "c"] {
            batch.started(id);
            assert_eq!(state(&batch, id), RunState::Installing);
        }
        assert_eq!(state(&batch, "d"), RunState::Waiting);
        // The count is of the addons that are done, plus one.
        assert_eq!(batch.shown_position(), 1);
        batch.installed("a", None, None);
        assert_eq!(batch.shown_position(), 2);
        batch.failed("b", "No zip for this game.".to_string());
        batch.held("c", question("C"));
        // A held addon is not done: it waits for its answer.
        assert_eq!(batch.shown_position(), 3);
        batch.started("d");
        batch.installed("d", Some("CurseForge also manages it.".to_string()), None);
        assert_eq!(batch.shown_position(), 4);
        assert!(!batch.is_over());
        batch.downloads_done();
        assert!(!batch.is_over());
        batch.kept("c");
        assert!(batch.is_over());
        assert_eq!(batch.shown_position(), 4);

        let summary = batch.summary();
        assert_eq!(summary.total, 4);
        assert_eq!(summary.installed, ["A", "D"]);
        assert_eq!(summary.skipped, ["C"]);
        assert_eq!(summary.failed[0].name, "B");
        assert!(summary.not_tried.is_empty());
        assert_eq!(summary.warnings, ["D: CurseForge also manages it."]);
        // What installed or was kept is unmarked; what failed stays marked.
        assert_eq!(batch.settled_ids(), ["a", "c", "d"]);
    }

    #[test]
    fn questions_wait_for_the_downloads_and_come_one_at_a_time_in_the_order_selected() {
        let asked = |batch: &InstallBatch| batch.asking().map(|(row, _)| row.id.clone());
        let mut batch = run_of(&["a", "b", "c"]);
        batch.held("b", question("B"));
        batch.held("a", question("A"));
        batch.started("c");
        // Nothing is asked while a download still runs.
        assert_eq!(asked(&batch), None);
        batch.installed("c", None, None);
        assert_eq!(asked(&batch), None);
        batch.downloads_done();
        assert_eq!(asked(&batch), Some("a".to_string()));
        // A yes installs it: the next question waits for that.
        batch.answering("a");
        assert_eq!(asked(&batch), None);
        assert_eq!(state(&batch, "a"), RunState::Installing);
        assert_eq!(batch.focus_id(), Some("a"));
        assert!(!batch.is_over());
        batch.installed("a", None, None);
        assert_eq!(asked(&batch), Some("b".to_string()));
        batch.kept("b");
        assert_eq!(asked(&batch), None);
        assert!(batch.is_over());
    }

    #[test]
    fn a_yes_that_finds_other_folders_in_the_way_asks_again() {
        let mut batch = run_of(&["a"]);
        batch.held("a", question("A"));
        batch.downloads_done();
        batch.answering("a");
        batch.held("a", question("A_Options"));
        let (row, asked) = batch.asking().expect("asked again");
        assert_eq!(row.id, "a");
        assert_eq!(asked.folders, ["A_Options"]);
        assert!(!batch.is_over());
    }

    #[test]
    fn a_stopped_run_leaves_what_is_not_done_untried() {
        let mut batch = run_of(&["a", "b", "c", "d"]);
        batch.started("a");
        batch.installed("a", None, None);
        batch.started("b");
        batch.held("d", question("D"));
        batch.stop();
        assert!(batch.stopping());
        assert!(!batch.is_over());
        // The task reports nothing more for B and C.
        batch.downloads_done();
        assert_eq!(state(&batch, "b"), RunState::NotTried);
        assert_eq!(state(&batch, "c"), RunState::NotTried);
        // D is downloaded, but a stopped run asks nothing.
        assert_eq!(batch.leave_held(), ["d"]);
        assert_eq!(state(&batch, "d"), RunState::NotTried);
        assert!(batch.is_over());
        assert_eq!(batch.summary().not_tried, ["B", "C", "D"]);
        assert_eq!(batch.settled_ids(), ["a"]);
    }

    #[test]
    fn a_list_that_was_not_read_again_stops_the_run_and_says_so_on_the_last_one_installed() {
        let mut batch = run_of(&["a", "b", "c"]);
        batch.installed("a", None, None);
        batch.installed("b", None, None);
        batch.failed("c", "No zip for this game.".to_string());
        batch.downloads_done();
        batch.list_not_read(None, "The list wasn't read again.".to_string());
        assert!(batch.stopping());
        assert_eq!(state(&batch, "a"), RunState::Installed(None));
        assert_eq!(
            state(&batch, "b"),
            RunState::Installed(Some("The list wasn't read again.".to_string()))
        );
        let summary = batch.summary();
        assert!(summary.unrefreshed);
        assert!(!summary.all_well());
    }

    #[test]
    fn the_screen_is_about_the_addon_asked_about_then_the_first_one_installing() {
        let mut batch = run_of(&["a", "b", "c"]);
        assert_eq!(batch.focus_id(), None);
        batch.started("a");
        batch.started("b");
        assert_eq!(batch.focus_id(), Some("a"));
        batch.installed("a", None, None);
        assert_eq!(batch.focus_id(), Some("b"));
        batch.held("b", question("B"));
        batch.installed("c", None, None);
        // Nothing installs and nothing is asked yet: the one that finished last.
        assert_eq!(batch.focus_id(), Some("c"));
        batch.downloads_done();
        assert_eq!(batch.focus_id(), Some("b"));
    }

    #[test]
    fn the_curseforge_question_is_asked_once_about_every_addon_it_manages() {
        let note = CURSEFORGE_ALSO_MANAGES.to_string();
        let mut batch = run_of(&["a", "b", "c"]);
        batch.installed("a", None, Some(vec!["A".to_string()]));
        batch.installed("b", None, None);
        batch.installed(
            "c",
            None,
            Some(vec!["C".to_string(), "C_Options".to_string()]),
        );
        batch.downloads_done();
        assert_eq!(
            batch.curseforge_to_ask(),
            Some(vec![
                "A".to_string(),
                "C".to_string(),
                "C_Options".to_string()
            ])
        );
        // An answer to some other CurseForge question is not about this run.
        batch.note_curseforge(None);
        assert_eq!(state(&batch, "a"), RunState::Installed(Some(note.clone())));
        batch.curseforge_asked(None);
        assert_eq!(batch.curseforge_to_ask(), None);
        // The answer says how it went on the rows it asked about, only.
        batch.note_curseforge(Some("Couldn't mark it.".to_string()));
        for id in ["a", "c"] {
            assert_eq!(
                state(&batch, id),
                RunState::Installed(Some("Couldn't mark it.".to_string()))
            );
        }
        assert_eq!(state(&batch, "b"), RunState::Installed(None));
        // Marked: the note goes.
        batch.note_curseforge(None);
        assert_eq!(state(&batch, "a"), RunState::Installed(None));
    }

    #[test]
    fn what_cant_be_asked_about_curseforge_is_added_to_the_rows_it_is_about() {
        let mut batch = run_of(&["a", "b"]);
        batch.installed("a", None, Some(vec!["A".to_string()]));
        batch.installed("b", None, None);
        batch.downloads_done();
        batch.curseforge_asked(Some("Quit CurseForge first."));
        assert_eq!(
            state(&batch, "a"),
            RunState::Installed(Some(format!(
                "{CURSEFORGE_ALSO_MANAGES} Quit CurseForge first."
            )))
        );
        assert_eq!(state(&batch, "b"), RunState::Installed(None));
    }

    #[test]
    fn the_answer_about_curseforge_keeps_what_else_a_row_says() {
        let mut batch = run_of(&["a", "b"]);
        batch.installed(
            "a",
            Some("Its source says to restart the game.".to_string()),
            Some(vec!["A".to_string()]),
        );
        batch.installed("b", None, Some(vec!["B".to_string()]));
        batch.downloads_done();
        batch.list_not_read(Some("b"), "The list wasn't read again.".to_string());
        assert_eq!(
            state(&batch, "a"),
            RunState::Installed(Some(format!(
                "Its source says to restart the game. {CURSEFORGE_ALSO_MANAGES}"
            )))
        );
        assert_eq!(
            state(&batch, "b"),
            RunState::Installed(Some(format!(
                "The list wasn't read again. {CURSEFORGE_ALSO_MANAGES}"
            )))
        );
        batch.curseforge_asked(None);
        // Marked: only CurseForge's part goes.
        batch.note_curseforge(None);
        assert_eq!(
            state(&batch, "a"),
            RunState::Installed(Some("Its source says to restart the game.".to_string()))
        );
        assert_eq!(
            state(&batch, "b"),
            RunState::Installed(Some("The list wasn't read again.".to_string()))
        );
        // Not marked: why not is added to what the row already says.
        batch.note_curseforge(Some("Couldn't mark it.".to_string()));
        assert_eq!(
            state(&batch, "b"),
            RunState::Installed(Some(
                "The list wasn't read again. Couldn't mark it.".to_string()
            ))
        );
    }

    #[test]
    fn a_list_that_was_not_read_again_says_so_on_the_addon_that_was_just_installed() {
        let mut batch = run_of(&["a", "b", "c"]);
        batch.installed("a", None, None);
        batch.installed("b", None, None);
        // "c" failed after "a" installed from its kept package: the warning
        // is about "a", not about whatever settled last.
        batch.failed("c", "No zip for this game.".to_string());
        batch.downloads_done();
        batch.list_not_read(Some("a"), "The list wasn't read again.".to_string());
        assert_eq!(
            state(&batch, "a"),
            RunState::Installed(Some("The list wasn't read again.".to_string()))
        );
        assert_eq!(state(&batch, "b"), RunState::Installed(None));
    }

    #[test]
    fn reading_the_list_again_turns_a_panic_into_a_list_that_was_not_read() {
        let read = read_list_again(|| panic!("the scan broke"));
        assert_eq!(
            read.expect_err("not read"),
            "reading the addon list stopped unexpectedly"
        );
        assert!(read_list_again(|| Err("no folder".to_string())).is_err());
    }

    /// A game's AddOns folder and the file of its addon list, in `temp`.
    fn game(temp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        std::fs::create_dir_all(&addon_dir).expect("addons");
        (temp.path().join("state.sqlite"), addon_dir)
    }

    fn asked(folders: &[&str]) -> ReplaceQuestion {
        ReplaceQuestion {
            name: "Bagnon".to_string(),
            folders: folders.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn a_yes_installs_from_the_kept_package_with_the_folders_asked_about_and_reads_the_list() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (state_db_file, addon_dir) = game(&temp);
        let install = HeldInstall::keep(
            "bagnon",
            asked(&["Bagnon"]),
            b"the package",
            Box::new(|_, _, bytes, agreed| {
                assert_eq!(bytes, b"the package");
                assert_eq!(agreed, Some(["Bagnon".to_string()].as_slice()));
                Ok(crate::install_run::Applied::Installed(InstalledPackage {
                    name: "Bagnon".to_string(),
                    parent_folder: "Bagnon".to_string(),
                    folders: vec!["Bagnon".to_string()],
                    warning: None,
                }))
            }),
        )
        .expect("kept");
        let package = install.package_path().to_path_buf();

        let (result, list) = install_held(&state_db_file, &addon_dir, install);
        assert!(
            matches!(&result, HeldInstallResult::Installed(installed) if installed.name == "Bagnon"),
            "{result:?}"
        );
        assert!(matches!(list, Some(Ok(_))), "{list:?}");
        assert!(!package.exists());
    }

    #[test]
    fn a_yes_that_has_to_ask_again_keeps_the_package_under_the_new_question() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (state_db_file, addon_dir) = game(&temp);
        let install = HeldInstall::keep(
            "bagnon",
            asked(&["Bagnon"]),
            b"the package",
            Box::new(|_, _, _, _| {
                Ok(crate::install_run::Applied::Asks(asked(&[
                    "Bagnon",
                    "Bagnon_Config",
                ])))
            }),
        )
        .expect("kept");
        let package = install.package_path().to_path_buf();

        let (result, list) = install_held(&state_db_file, &addon_dir, install);
        let HeldInstallResult::AsksAgain(again, held) = result else {
            panic!("expected it to ask again, got {result:?}");
        };
        assert_eq!(again, asked(&["Bagnon", "Bagnon_Config"]));
        // Nothing installed, so the list is not read again.
        assert_eq!(list, None);
        let held = held.take();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].question, again);
        assert!(package.exists());
    }

    #[test]
    fn a_yes_fails_and_drops_the_package_when_the_addon_list_cannot_be_opened() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (_, addon_dir) = game(&temp);
        let install = HeldInstall::keep(
            "bagnon",
            asked(&["Bagnon"]),
            b"the package",
            Box::new(|_, _, _, _| panic!("nothing is installed without the addon list")),
        )
        .expect("kept");
        let package = install.package_path().to_path_buf();

        // A folder is not an addon list.
        let (result, list) = install_held(temp.path(), &addon_dir, install);
        assert!(matches!(result, HeldInstallResult::Failed(_)), "{result:?}");
        assert_eq!(list, None);
        assert!(!package.exists());
    }

    #[tokio::test]
    async fn a_run_fails_every_addon_when_the_addon_list_cannot_be_opened() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (_, addon_dir) = game(&temp);
        let targets = ["a", "b"].map(|id| InstallTarget {
            id: id.to_string(),
            from: InstallFrom::Wago {
                target: id.to_string(),
            },
        });
        let (_stop, stop_asked) = StopInstalls::new();
        let mut events = Vec::new();

        let ended = run_install_run_task(
            temp.path(),
            &addon_dir,
            &targets,
            None,
            stop_asked,
            |event| events.push(event),
        )
        .await;
        assert!(ended.held.take().is_empty());
        assert_eq!(ended.list, None);
        assert_eq!(ended.crashed, None);
        let failed: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                InstallEvent::Finished {
                    id,
                    result: InstallResult::Failed(_),
                } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(failed, ["a", "b"]);
    }

    /// The game was patched to a version LemonUp has no rules for while Install was open.
    /// Every addon of the run fails with that, before a source is asked.
    #[tokio::test]
    async fn a_run_fails_every_addon_on_a_game_version_without_rules() {
        let temp = tempfile::tempdir().expect("tempdir");
        let wow = temp.path().join("World of Warcraft");
        let addon_dir = wow.join("_anniversary_").join("Interface").join("AddOns");
        std::fs::create_dir_all(&addon_dir).expect("addons dir");
        std::fs::write(
            wow.join(".build.info"),
            "Active!DEC:1|Version!STRING:0|Product!STRING:0\n1|6.0.1.65000|wow_anniversary\n",
        )
        .expect("build info");
        let state_db_file = temp.path().join("state.sqlite");
        drop(lemonup_core::StateDatabase::open(&state_db_file).expect("db"));
        let targets = ["a", "b"].map(|id| InstallTarget {
            id: id.to_string(),
            from: InstallFrom::Wago {
                target: id.to_string(),
            },
        });
        let (_stop, stop_asked) = StopInstalls::new();
        let mut events = Vec::new();

        let ended = run_install_run_task(
            &state_db_file,
            &addon_dir,
            &targets,
            Some("key".to_string()),
            stop_asked,
            |event| events.push(event),
        )
        .await;
        assert!(ended.held.take().is_empty());
        assert_eq!(ended.list, None);
        let failed: Vec<(&str, String)> = events
            .iter()
            .filter_map(|event| match event {
                InstallEvent::Finished {
                    id,
                    result: InstallResult::Failed(error),
                } => Some((id.as_str(), error.to_string())),
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 2, "nothing was started: {events:?}");
        for (id, (failed, error)) in ["a", "b"].into_iter().zip(&failed) {
            assert_eq!(*failed, id);
            assert!(
                error.contains("LemonUp doesn't support game version 6.0.1 yet"),
                "{error}"
            );
        }
        assert_eq!(failed.len(), 2);
    }

    #[tokio::test]
    async fn a_run_whose_task_panicked_still_ends_and_reads_the_list_again() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (state_db_file, addon_dir) = game(&temp);
        let run = tokio::spawn(async { panic!("the install task broke") });

        let ended = run_task_end(run, &state_db_file, &addon_dir).await;
        assert!(ended.crashed.is_some());
        assert!(matches!(ended.list, Some(Ok(_))), "{:?}", ended.list);
        assert!(ended.held.take().is_empty());
    }
}
