//! Installing several addons in one run. Their packages download several at once within
//! [`SourceLimits`], and each addon's folders and database row change one addon at a time, in
//! the order they were selected, the way `update::apply_live_updates_in` updates.
//!
//! An install that would replace folders already in the AddOns folder changes nothing: its
//! package is kept and it comes back as a [`HeldInstall`], to finish from that package once
//! the person said yes.

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use lemonup_core::{GameFlavor, SourceKind, StateDatabase};
use tokio::sync::watch;

use crate::source_error::{SourceError, SourceErrorKind};
use crate::source_limits::SourceLimits;

/// At most this many addons are downloading, or downloaded and waiting for their turn, at
/// once, so the packages that wait in memory stay few.
const INSTALL_WINDOW: usize = 6;

/// Where one addon of a run installs from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallFrom {
    /// A Wago.io addon, by its id or link.
    Wago { target: String },
    /// A GitHub repository, by its link.
    Github { target: String },
    /// A WoWInterface addon, by its id or link.
    Wowinterface { target: String },
    /// A TukUI addon, by its name.
    Tukui { target: String },
}

impl InstallFrom {
    fn source(&self) -> SourceKind {
        match self {
            Self::Wago { .. } => SourceKind::Wago,
            Self::Github { .. } => SourceKind::GitHub,
            Self::Wowinterface { .. } => SourceKind::WowInterface,
            Self::Tukui { .. } => SourceKind::Tukui,
        }
    }
}

/// One addon of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallTarget {
    /// What the run calls it: events name it by this.
    pub(crate) id: String,
    pub(crate) from: InstallFrom,
}

/// An addon a run installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstalledPackage {
    pub(crate) name: String,
    pub(crate) parent_folder: String,
    /// Every folder it put in the AddOns folder.
    pub(crate) folders: Vec<String>,
    /// What its source wants said about the install, as a single install says it.
    pub(crate) warning: Option<String>,
}

/// The question an install waits on: its package would replace folders already in the AddOns
/// folder. Nothing changed for it yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplaceQuestion {
    /// The addon already there when it has a name, else the one being installed.
    pub(crate) name: String,
    /// Exactly the folders a yes replaces.
    pub(crate) folders: Vec<String>,
}

/// What applying a downloaded package did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Applied {
    Installed(InstalledPackage),
    /// Nothing changed: the person has to agree to replacing these folders first.
    Asks(ReplaceQuestion),
}

impl Applied {
    /// What a source's own install of a downloaded package came to. Folders in the way that
    /// the yes, if there was one, did not name ask (again) and change nothing. The question
    /// names the addon already there when it has a name, else `name`.
    pub(crate) fn from_install(
        installed: Result<InstalledPackage, SourceError>,
        name: &str,
    ) -> Result<Self, SourceError> {
        match installed {
            Ok(installed) => Ok(Self::Installed(installed)),
            Err(error) if error.kind == SourceErrorKind::FoldersInTheWay => {
                let clash = error.clash.map(|clash| *clash).unwrap_or_default();
                Ok(Self::Asks(ReplaceQuestion {
                    name: clash.existing_name.unwrap_or_else(|| name.to_string()),
                    folders: clash.replaceable,
                }))
            }
            Err(error) => Err(error),
        }
    }
}

/// Applies a downloaded package: plan, folder swap and database write. Its last argument is
/// the folders the person said yes to replacing, `None` when nobody was asked. May be called
/// again later for a held install.
pub(crate) type ApplyInstall = Box<
    dyn Fn(&mut StateDatabase, &Path, &[u8], Option<&[String]>) -> Result<Applied, SourceError>
        + Send,
>;

/// What the network part of one addon's install produced: the package, and how to apply it.
pub(crate) struct PreparedInstall {
    bytes: Vec<u8>,
    apply: ApplyInstall,
}

impl PreparedInstall {
    pub(crate) fn new(
        bytes: Vec<u8>,
        apply: impl Fn(
            &mut StateDatabase,
            &Path,
            &[u8],
            Option<&[String]>,
        ) -> Result<Applied, SourceError>
        + Send
        + 'static,
    ) -> Self {
        Self {
            bytes,
            apply: Box::new(apply),
        }
    }
}

/// What the network part of one addon's install gets to work with.
pub(crate) struct PrepareInstall {
    pub(crate) from: InstallFrom,
    pub(crate) client: reqwest::Client,
    /// The flavor of the AddOns folder being installed into.
    pub(crate) flavor: GameFlavor,
    pub(crate) wago_api_key: Option<String>,
}

/// How one addon of a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallResult {
    Installed(InstalledPackage),
    /// Downloaded and kept, waiting for a yes to this question.
    Held(ReplaceQuestion),
    Failed(SourceError),
    /// Never asked for: its source stopped answering, or the run was stopped.
    NotTried,
}

/// What a running install reports as it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InstallEvent {
    /// The request for this addon is going out now.
    Started { id: String },
    /// This addon is done: installed, held, failed or not tried.
    Finished { id: String, result: InstallResult },
}

/// Asks a running install to stop. Clones ask the same run.
#[derive(Debug, Clone)]
pub(crate) struct StopInstalls(Arc<watch::Sender<bool>>);

/// The run's end of [`StopInstalls`].
pub(crate) struct StopAsked(watch::Receiver<bool>);

impl StopInstalls {
    pub(crate) fn new() -> (Self, StopAsked) {
        let (sender, receiver) = watch::channel(false);
        (Self(Arc::new(sender)), StopAsked(receiver))
    }

    /// Nothing more starts, downloads still running are dropped, and the addons not installed
    /// yet are reported as not tried. The addon whose folders are changing right now finishes.
    pub(crate) fn stop(&self) {
        self.0.send_replace(true);
    }
}

impl PartialEq for StopInstalls {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for StopInstalls {}

impl StopAsked {
    fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// Waits until a stop is asked. Never returns when nobody can ask any more.
    async fn asked(&mut self) {
        loop {
            if *self.0.borrow_and_update() {
                return;
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// Which addons left a failure would hit too: all of them without a connection; those from
/// the same source when it refused the key; none for a failure of this addon alone. A source
/// that asked to slow down is kept by [`SourceLimits`].
#[derive(Debug, Clone, Default)]
struct Halts(Arc<Mutex<HaltedSources>>);

#[derive(Debug, Default)]
struct HaltedSources {
    all: bool,
    sources: Vec<SourceKind>,
    /// The sources that asked an addon of this run to slow down.
    limited: Vec<SourceKind>,
}

impl Halts {
    fn note(&self, source: SourceKind, error: &SourceError) {
        let mut halted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match error.kind {
            SourceErrorKind::NoConnection => halted.all = true,
            SourceErrorKind::KeyRejected if !halted.sources.contains(&source) => {
                halted.sources.push(source);
            }
            SourceErrorKind::SlowDown if !error.skipped && !halted.limited.contains(&source) => {
                halted.limited.push(source);
            }
            _ => {}
        }
    }

    /// Whether `source` asked an addon of this run to slow down. That addon says so; the
    /// ones never asked for because of it are left untried.
    fn limited_here(&self, source: SourceKind) -> bool {
        let halted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        halted.limited.contains(&source)
    }

    fn stops(&self, source: SourceKind) -> bool {
        let halted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        halted.all || halted.sources.contains(&source)
    }
}

/// A downloaded package whose install waits for a yes, kept in its own temp folder until the
/// install finishes or is skipped. Dropping it removes the folder. Nothing on disk or in the
/// database changed for it.
pub(crate) struct HeldInstall {
    pub(crate) id: String,
    pub(crate) question: ReplaceQuestion,
    dir: tempfile::TempDir,
    apply: ApplyInstall,
}

impl std::fmt::Debug for HeldInstall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeldInstall")
            .field("id", &self.id)
            .field("question", &self.question)
            .field("dir", &self.dir.path())
            .finish_non_exhaustive()
    }
}

const HELD_PACKAGE_FILE: &str = "package.zip";

/// What a yes to a held install's question did.
#[derive(Debug)]
pub(crate) enum HeldOutcome {
    Installed(InstalledPackage),
    /// The folders in the way changed since the question: nothing was replaced, and the new
    /// question names what a yes replaces now. The package is still kept.
    AsksAgain(HeldInstall),
    Failed(SourceError),
}

impl HeldInstall {
    pub(crate) fn keep(
        id: &str,
        question: ReplaceQuestion,
        bytes: &[u8],
        apply: ApplyInstall,
    ) -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("lemonup-held-install-")
            .tempdir()
            .map_err(|error| error.to_string())?;
        std::fs::write(dir.path().join(HELD_PACKAGE_FILE), bytes)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            id: id.to_string(),
            question,
            dir,
            apply,
        })
    }

    #[cfg(test)]
    pub(crate) fn package_path(&self) -> &Path {
        self.dir.path()
    }

    /// Installs from the kept package, replacing exactly the folders the question named, then
    /// removes the package.
    pub(crate) fn install(self, database: &mut StateDatabase, addon_dir: &Path) -> HeldOutcome {
        let applied = std::fs::read(self.dir.path().join(HELD_PACKAGE_FILE))
            .map_err(|error| SourceError::from(error.to_string()))
            .and_then(|bytes| {
                (self.apply)(database, addon_dir, &bytes, Some(&self.question.folders))
            });
        match applied {
            Ok(Applied::Asks(question)) => HeldOutcome::AsksAgain(Self { question, ..self }),
            Ok(Applied::Installed(installed)) => {
                let _ = self.dir.close();
                HeldOutcome::Installed(installed)
            }
            Err(error) => {
                let _ = self.dir.close();
                HeldOutcome::Failed(error)
            }
        }
    }

    /// Skips the install and removes the kept package.
    pub(crate) fn discard(self) {
        let _ = self.dir.close();
    }
}

/// Installs `targets`. Downloads run several at once within [`SourceLimits::standard`], but
/// each addon's folders and database row change one addon at a time, in the order of
/// `targets`. An addon whose package would replace folders already in the AddOns folder is
/// held: the held installs come back with their packages kept.
pub(crate) async fn run_installs(
    database: &mut StateDatabase,
    addon_dir: &Path,
    targets: &[InstallTarget],
    wago_api_key: Option<&str>,
    stop: StopAsked,
    on_event: impl FnMut(InstallEvent),
) -> Vec<HeldInstall> {
    run_installs_in(
        database,
        addon_dir,
        targets,
        wago_api_key,
        &SourceLimits::standard(),
        stop,
        prepare_install,
        on_event,
    )
    .await
}

/// The network part of one addon's install, from the addon's own source.
pub(crate) async fn prepare_install(
    request: PrepareInstall,
) -> Result<PreparedInstall, SourceError> {
    let PrepareInstall {
        from,
        client,
        flavor,
        wago_api_key,
    } = request;
    match from {
        InstallFrom::Wago { target } => {
            let api_key = wago_api_key.ok_or_else(no_wago_key)?;
            crate::wago::prepare_wago_install(client, target, api_key, flavor).await
        }
        InstallFrom::Github { target } => {
            crate::github::prepare_github_install(client, target, flavor).await
        }
        InstallFrom::Wowinterface { target } => {
            crate::wowinterface::prepare_wowinterface_install(client, target).await
        }
        InstallFrom::Tukui { target } => {
            crate::tukui::prepare_tukui_install(client, target, flavor).await
        }
    }
}

fn no_wago_key() -> SourceError {
    "Wago API key not configured".into()
}

/// Why an install whose task stopped without a result failed.
fn install_stopped_unexpectedly() -> SourceError {
    "the install stopped unexpectedly".into()
}

/// Where one addon stands before its turn.
enum Turn {
    /// Its source stopped answering before it was asked.
    NotAsked,
    Prepared(Result<PreparedInstall, SourceError>),
}

/// The install engine. `prepare` builds the network part of one addon's install; the tasks
/// only wait for the network. Every folder change and database write happens here, one addon
/// at a time and in the order of `targets`: an addon whose download ended early waits for the
/// addons before it, so download speed never decides which of two addons gets a folder both
/// ship.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_installs_in<F, Fut>(
    database: &mut StateDatabase,
    addon_dir: &Path,
    targets: &[InstallTarget],
    wago_api_key: Option<&str>,
    limits: &SourceLimits,
    mut stop: StopAsked,
    mut prepare: F,
    mut on_event: impl FnMut(InstallEvent),
) -> Vec<HeldInstall>
where
    F: FnMut(PrepareInstall) -> Fut,
    Fut: Future<Output = Result<PreparedInstall, SourceError>> + Send + 'static,
{
    let flavor = GameFlavor::for_addons_dir(addon_dir);
    let halts = Halts::default();
    let mut held = Vec::new();
    // The sources a failed addon of this run already says are rate limited.
    let mut told_limited: Vec<SourceKind> = Vec::new();

    // Built once for the run, the first time an addon needs one, as for updates.
    let mut general_client: Option<Result<reqwest::Client, String>> = None;
    let mut github_client: Option<Result<reqwest::Client, String>> = None;

    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
    let mut join_set = tokio::task::JoinSet::new();
    // Which addon each task prepares, so a task that panics still finishes its own addon.
    let mut task_index = std::collections::HashMap::new();
    let mut turns: Vec<Option<Turn>> = targets.iter().map(|_| None).collect();
    let mut spawned = vec![false; targets.len()];
    // Spawned and not yet applied.
    let mut out = 0;
    let mut next_spawn = 0;
    let mut next_apply = 0;

    'run: loop {
        if stop.is_set() {
            break;
        }
        // Downloads start in the order selected while the window has room.
        while next_spawn < targets.len() && out < INSTALL_WINDOW {
            let index = next_spawn;
            next_spawn += 1;
            let target = &targets[index];
            let source = target.from.source();
            if halts.stops(source) {
                turns[index] = Some(Turn::NotAsked);
                continue;
            }
            let api_key = match &target.from {
                InstallFrom::Wago { .. } => match wago_api_key {
                    Some(api_key) => Some(api_key.to_string()),
                    None => {
                        turns[index] = Some(Turn::Prepared(Err(no_wago_key())));
                        continue;
                    }
                },
                InstallFrom::Github { .. }
                | InstallFrom::Wowinterface { .. }
                | InstallFrom::Tukui { .. } => None,
            };
            let client = if source == SourceKind::GitHub {
                github_client.get_or_insert_with(crate::github::build_github_client)
            } else {
                general_client.get_or_insert_with(|| {
                    crate::http::client_builder()
                        .build()
                        .map_err(|error| error.to_string())
                })
            };
            let client = match client {
                Ok(client) => client.clone(),
                Err(detail) => {
                    // No request goes out, so there is no `Started`.
                    turns[index] = Some(Turn::Prepared(Err(detail.clone().into())));
                    continue;
                }
            };
            let prepared = prepare(PrepareInstall {
                from: target.from.clone(),
                client,
                flavor,
                wago_api_key: api_key,
            });
            let task = spawn_prepare(
                &mut join_set,
                limits,
                &halts,
                &started_tx,
                index,
                source,
                prepared,
            );
            task_index.insert(task, index);
            spawned[index] = true;
            out += 1;
        }

        // Each addon whose turn has come and whose download is done is applied now.
        let mut applied = false;
        while let Some(turn) = turns.get_mut(next_apply).and_then(Option::take) {
            // Its task sent `Started` before it ended, so that goes out first.
            while let Ok(index) = started_rx.try_recv() {
                on_event(InstallEvent::Started {
                    id: targets[index].id.clone(),
                });
            }
            // A stop leaves the addons not applied yet alone, downloaded or not.
            if stop.is_set() {
                break 'run;
            }
            let target = &targets[next_apply];
            let source = target.from.source();
            let result = match turn {
                Turn::NotAsked => InstallResult::NotTried,
                Turn::Prepared(Err(error)) => {
                    // The addon a source asked to slow down says so, and the ones never
                    // asked for because of it are left untried, whichever comes first in
                    // the run. For a source paused since before the run, the first says so.
                    let limited = error.kind == SourceErrorKind::SlowDown;
                    if limited
                        && error.skipped
                        && (told_limited.contains(&source) || halts.limited_here(source))
                    {
                        InstallResult::NotTried
                    } else {
                        if limited && !told_limited.contains(&source) {
                            told_limited.push(source);
                        }
                        InstallResult::Failed(error)
                    }
                }
                Turn::Prepared(Ok(PreparedInstall { bytes, apply })) => {
                    match apply(database, addon_dir, &bytes, None) {
                        Ok(Applied::Installed(installed)) => InstallResult::Installed(installed),
                        Ok(Applied::Asks(question)) => {
                            match HeldInstall::keep(&target.id, question.clone(), &bytes, apply) {
                                Ok(install) => {
                                    held.push(install);
                                    InstallResult::Held(question)
                                }
                                Err(detail) => InstallResult::Failed(detail.into()),
                            }
                        }
                        Err(error) => InstallResult::Failed(error),
                    }
                }
            };
            if spawned[next_apply] {
                out -= 1;
            }
            on_event(InstallEvent::Finished {
                id: target.id.clone(),
                result,
            });
            next_apply += 1;
            applied = true;
        }
        if next_apply == targets.len() {
            return held;
        }
        if applied {
            // The window may have room again.
            continue;
        }

        tokio::select! {
            biased;
            () = stop.asked() => {}
            Some(index) = started_rx.recv() => {
                on_event(InstallEvent::Started { id: targets[index].id.clone() });
            }
            joined = join_set.join_next_with_id() => {
                let Some(joined) = joined else {
                    // A safety net: every addon whose task never reported fails.
                    for index in next_apply..targets.len() {
                        if spawned[index] && turns[index].is_none() {
                            turns[index] =
                                Some(Turn::Prepared(Err(install_stopped_unexpectedly())));
                        }
                    }
                    continue;
                };
                let (index, turn) = match joined {
                    Ok((_task, (index, turn))) => (index, turn),
                    // A task that panicked or was canceled fails its own addon. One that is
                    // somehow unknown is caught by the safety net.
                    Err(error) => {
                        let Some(&index) = task_index.get(&error.id()) else {
                            continue;
                        };
                        (index, Turn::Prepared(Err(install_stopped_unexpectedly())))
                    }
                };
                turns[index] = Some(turn);
            }
        }
    }

    // Stopped: the downloads still running are dropped, and nothing else is applied.
    join_set.abort_all();
    for target in &targets[next_apply..] {
        on_event(InstallEvent::Finished {
            id: target.id.clone(),
            result: InstallResult::NotTried,
        });
    }
    held
}

/// Runs one addon's download in its own task: it waits for its permits, says it started,
/// then waits for the source, and gives the permits back before it ends. The task does no
/// database work. Returns the task's id.
fn spawn_prepare(
    join_set: &mut tokio::task::JoinSet<(usize, Turn)>,
    limits: &SourceLimits,
    halts: &Halts,
    started_tx: &tokio::sync::mpsc::UnboundedSender<usize>,
    index: usize,
    source: SourceKind,
    prepared: impl Future<Output = Result<PreparedInstall, SourceError>> + Send + 'static,
) -> tokio::task::Id {
    let limits = limits.clone();
    let halts = halts.clone();
    let started_tx = started_tx.clone();
    join_set
        .spawn(async move {
            let permit = limits.acquire(source).await;
            // A source that stopped answering while this one waited is not asked.
            if halts.stops(source) {
                return (index, Turn::NotAsked);
            }
            // Neither is one that asked LemonUp to slow down; no request, no `Started`.
            if let Some(skipped) = limits.skip(source) {
                return (index, Turn::Prepared(Err(skipped)));
            }
            // The engine stops listening only when it gave up on the run; the task still ends.
            let _ = started_tx.send(index);
            let prepared = prepared.await;
            // Before the permit goes back, so an addon waiting for it knows. The halts first:
            // an addon skipped because the limits paused its source must already find the
            // source limited in this run, or it would say so in place of the one that was told.
            if let Err(error) = &prepared {
                halts.note(source, error);
                limits.note(source, error);
            }
            drop(permit);
            (index, Turn::Prepared(prepared))
        })
        .id()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use tempfile::tempdir;

    fn game(temp: &tempfile::TempDir) -> (PathBuf, StateDatabase) {
        let addon_dir = temp
            .path()
            .join("_retail_")
            .join("Interface")
            .join("AddOns");
        std::fs::create_dir_all(&addon_dir).expect("addons");
        let database = StateDatabase::open(temp.path().join("state.sqlite")).expect("open db");
        (addon_dir, database)
    }

    fn github(id: &str) -> InstallTarget {
        InstallTarget {
            id: id.to_string(),
            from: InstallFrom::Github {
                target: id.to_string(),
            },
        }
    }

    fn wago(id: &str) -> InstallTarget {
        InstallTarget {
            id: id.to_string(),
            from: InstallFrom::Wago {
                target: id.to_string(),
            },
        }
    }

    /// The id of the addon a request is for: the tests' targets are their ids.
    fn id_of(request: &PrepareInstall) -> String {
        match &request.from {
            InstallFrom::Wago { target }
            | InstallFrom::Github { target }
            | InstallFrom::Wowinterface { target }
            | InstallFrom::Tukui { target } => target.clone(),
        }
    }

    fn package(name: &str) -> InstalledPackage {
        InstalledPackage {
            name: name.to_string(),
            parent_folder: name.to_string(),
            folders: vec![name.to_string()],
            warning: None,
        }
    }

    type Noted = Arc<Mutex<Vec<String>>>;

    fn noted(list: &Noted) -> Vec<String> {
        list.lock().expect("noted").clone()
    }

    /// A package that installs as `name`, noting its turn in `applied`.
    fn installs(name: &str, applied: &Noted) -> PreparedInstall {
        let (name, applied) = (name.to_string(), Arc::clone(applied));
        PreparedInstall::new(name.clone().into_bytes(), move |_, _, _, _| {
            applied.lock().expect("applied").push(name.clone());
            Ok(Applied::Installed(package(&name)))
        })
    }

    /// A package whose folder `name` is already there: it asks, and installs once the yes
    /// names that folder, from the bytes it was downloaded with.
    fn asks(name: &str, applied: &Noted) -> PreparedInstall {
        let (name, applied) = (name.to_string(), Arc::clone(applied));
        PreparedInstall::new(name.clone().into_bytes(), move |_, _, bytes, agreed| {
            if agreed != Some(std::slice::from_ref(&name)) {
                return Ok(Applied::Asks(ReplaceQuestion {
                    name: name.clone(),
                    folders: vec![name.clone()],
                }));
            }
            assert_eq!(bytes, name.as_bytes(), "the kept package");
            applied.lock().expect("applied").push(name.clone());
            Ok(Applied::Installed(package(&name)))
        })
    }

    /// Runs the engine to its end with `limits`, a Wago.io key and nobody stopping it,
    /// noting every event.
    async fn run_with<F, Fut>(
        targets: &[InstallTarget],
        limits: &SourceLimits,
        prepare: F,
        events: &mut Vec<InstallEvent>,
    ) -> Vec<HeldInstall>
    where
        F: FnMut(PrepareInstall) -> Fut,
        Fut: Future<Output = Result<PreparedInstall, SourceError>> + Send + 'static,
    {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let (_stop, stop_asked) = StopInstalls::new();
        let run = run_installs_in(
            &mut database,
            &addon_dir,
            targets,
            Some("key"),
            limits,
            stop_asked,
            prepare,
            |event| events.push(event),
        );
        tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("the run ends")
    }

    /// How each addon ended, in the order the engine said so.
    fn finished(events: &[InstallEvent]) -> Vec<(String, InstallResult)> {
        events
            .iter()
            .filter_map(|event| match event {
                InstallEvent::Finished { id, result } => Some((id.clone(), result.clone())),
                InstallEvent::Started { .. } => None,
            })
            .collect()
    }

    fn started(events: &[InstallEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                InstallEvent::Started { id } => Some(id.clone()),
                InstallEvent::Finished { .. } => None,
            })
            .collect()
    }

    fn installed(name: &str) -> (String, InstallResult) {
        (name.to_string(), InstallResult::Installed(package(name)))
    }

    fn not_tried(name: &str) -> (String, InstallResult) {
        (name.to_string(), InstallResult::NotTried)
    }

    /// Three downloads that each wait for the other two: only downloads that run at the
    /// same time get past the barrier.
    #[tokio::test]
    async fn downloads_run_at_the_same_time() {
        let applied = Noted::default();
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut events = Vec::new();
        let held = run_with(
            &[github("A"), github("B"), github("C")],
            &SourceLimits::standard(),
            |request| {
                let barrier = Arc::clone(&barrier);
                let prepared = installs(&id_of(&request), &applied);
                async move {
                    barrier.wait().await;
                    Ok(prepared)
                }
            },
            &mut events,
        )
        .await;

        assert!(held.is_empty());
        assert_eq!(
            finished(&events),
            [installed("A"), installed("B"), installed("C")]
        );
        assert_eq!(started(&events).len(), 3);
    }

    /// With the first download held back, no more than six addons are ever out or waiting
    /// for their turn; once it ends, all twelve install.
    #[tokio::test]
    async fn no_more_than_six_installs_wait_at_once() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let targets: Vec<InstallTarget> = (1..=12).map(|n| github(&format!("A{n:02}"))).collect();
        // Room for every request, so only the window holds them back.
        let limits = SourceLimits::new(64, 64, 64, 64, 64);
        let applied = Noted::default();
        let asked = AtomicUsize::new(0);
        let (gate, gate_opened) = tokio::sync::oneshot::channel::<()>();
        let gate_opened = Mutex::new(Some(gate_opened));
        let (_stop, stop_asked) = StopInstalls::new();

        let run = run_installs_in(
            &mut database,
            &addon_dir,
            &targets,
            None,
            &limits,
            stop_asked,
            |request: PrepareInstall| {
                asked.fetch_add(1, Ordering::SeqCst);
                let id = id_of(&request);
                let gate_opened = (id == "A01")
                    .then(|| gate_opened.lock().expect("gate").take())
                    .flatten();
                let prepared = installs(&id, &applied);
                async move {
                    if let Some(gate_opened) = gate_opened {
                        gate_opened.await.expect("the gate opens");
                    }
                    Ok(prepared)
                }
            },
            |_| {},
        );
        let asked = &asked;
        let control = async move {
            while asked.load(Ordering::SeqCst) < 6 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Time for more to start, if anything let them.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let before = asked.load(Ordering::SeqCst);
            gate.send(()).expect("the first download still waits");
            before
        };
        let (held, before) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(run, control)
        })
        .await
        .expect("the run ends once the first download does");

        assert!(held.is_empty());
        assert_eq!(before, 6);
        assert_eq!(asked.load(Ordering::SeqCst), 12);
        assert_eq!(noted(&applied).len(), 12);
    }

    /// The last download ends first and each one lets the one before it end, yet the
    /// packages are applied and finished in the order selected: download speed never decides
    /// which of two addons gets a folder both ship.
    #[tokio::test]
    async fn packages_are_applied_in_the_order_selected_whatever_order_downloads_end() {
        let applied = Noted::default();
        let ended = Noted::default();
        let (b_may_end, b_waits) = tokio::sync::oneshot::channel::<()>();
        let (a_may_end, a_waits) = tokio::sync::oneshot::channel::<()>();
        let mut waits = std::collections::HashMap::from([("A", a_waits), ("B", b_waits)]);
        let mut releases = std::collections::HashMap::from([("C", b_may_end), ("B", a_may_end)]);
        let mut events = Vec::new();
        run_with(
            &[github("A"), github("B"), github("C")],
            &SourceLimits::standard(),
            |request| {
                let id = id_of(&request);
                let wait = waits.remove(id.as_str());
                let release = releases.remove(id.as_str());
                let prepared = installs(&id, &applied);
                let ended = Arc::clone(&ended);
                async move {
                    if let Some(wait) = wait {
                        wait.await.expect("the addon it waits for ends");
                    }
                    ended.lock().expect("ended").push(id);
                    if let Some(release) = release {
                        let _ = release.send(());
                    }
                    Ok(prepared)
                }
            },
            &mut events,
        )
        .await;

        assert_eq!(noted(&ended), ["C", "B", "A"]);
        assert_eq!(noted(&applied), ["A", "B", "C"]);
        assert_eq!(
            finished(&events),
            [installed("A"), installed("B"), installed("C")]
        );
    }

    /// An addon whose folder is already there changes nothing and holds nobody up: it comes
    /// back with its package kept, and a yes installs it from that package, with no second
    /// download.
    #[tokio::test]
    async fn an_install_that_has_to_ask_is_held_with_its_package_and_the_rest_go_on() {
        let applied = Noted::default();
        let downloads = AtomicUsize::new(0);
        let mut events = Vec::new();
        let mut held = run_with(
            &[github("A"), github("B")],
            &SourceLimits::standard(),
            |request| {
                downloads.fetch_add(1, Ordering::SeqCst);
                let id = id_of(&request);
                let prepared = if id == "A" {
                    asks(&id, &applied)
                } else {
                    installs(&id, &applied)
                };
                async move { Ok(prepared) }
            },
            &mut events,
        )
        .await;

        let question = ReplaceQuestion {
            name: "A".to_string(),
            folders: vec!["A".to_string()],
        };
        assert_eq!(
            finished(&events),
            [
                ("A".to_string(), InstallResult::Held(question.clone())),
                installed("B"),
            ]
        );
        // Nothing was applied for A.
        assert_eq!(noted(&applied), ["B"]);
        assert_eq!(held.len(), 1);
        let install = held.remove(0);
        assert_eq!((install.id.as_str(), &install.question), ("A", &question));
        let kept = install.package_path().to_path_buf();
        assert_eq!(
            std::fs::read(kept.join(HELD_PACKAGE_FILE)).expect("the kept package"),
            b"A"
        );

        // The yes: installed from the kept package, which then goes.
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let outcome = install.install(&mut database, &addon_dir);
        assert!(
            matches!(&outcome, HeldOutcome::Installed(installed) if *installed == package("A")),
            "{outcome:?}"
        );
        assert_eq!(noted(&applied), ["B", "A"]);
        assert!(!kept.exists());
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_no_removes_the_kept_package_and_installs_nothing() {
        let applied = Noted::default();
        let PreparedInstall { bytes, apply } = asks("A", &applied);
        let question = ReplaceQuestion {
            name: "A".to_string(),
            folders: vec!["A".to_string()],
        };
        let install = HeldInstall::keep("A", question, &bytes, apply).expect("kept");
        let kept = install.package_path().to_path_buf();
        assert!(kept.exists());
        install.discard();
        assert!(!kept.exists());
        assert!(noted(&applied).is_empty());
    }

    /// The folders in the way are not the ones the question named any more: the yes
    /// replaces nothing, and the install is still held, with what a yes replaces now.
    #[test]
    fn a_yes_to_folders_that_changed_since_asks_again_and_keeps_the_package() {
        let applied = Noted::default();
        let PreparedInstall { bytes, apply } = asks("A", &applied);
        let stale = ReplaceQuestion {
            name: "A".to_string(),
            folders: vec!["A_Old".to_string()],
        };
        let install = HeldInstall::keep("A", stale, &bytes, apply).expect("kept");
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);

        let HeldOutcome::AsksAgain(install) = install.install(&mut database, &addon_dir) else {
            panic!("expected the install to ask again");
        };
        assert_eq!(install.question.folders, ["A"]);
        assert!(install.package_path().join(HELD_PACKAGE_FILE).exists());
        assert!(noted(&applied).is_empty());
        // A yes to the new question installs it.
        let outcome = install.install(&mut database, &addon_dir);
        assert!(matches!(outcome, HeldOutcome::Installed(_)), "{outcome:?}");
        assert_eq!(noted(&applied), ["A"]);
    }

    /// Marks its flag when the download it is in is dropped.
    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A stop drops the downloads still running and applies nothing more: not even a
    /// package already downloaded that waits for its turn.
    #[tokio::test]
    async fn a_stop_drops_running_downloads_and_leaves_what_is_not_installed_untried() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let applied = Noted::default();
        let dropped = Arc::new(AtomicUsize::new(0));
        let downloaded = Arc::new(tokio::sync::Notify::new());
        let (stop, stop_asked) = StopInstalls::new();
        let mut events = Vec::new();
        let targets = [github("A"), github("B"), github("C"), github("D")];
        let limits = SourceLimits::standard();

        let run = run_installs_in(
            &mut database,
            &addon_dir,
            &targets,
            None,
            &limits,
            stop_asked,
            |request: PrepareInstall| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                let guard = (id == "B").then(|| Dropped(Arc::clone(&dropped)));
                let downloaded = Arc::clone(&downloaded);
                async move {
                    let _guard = guard;
                    match id.as_str() {
                        // Installs, then the stop comes.
                        "A" => {}
                        // Never answers.
                        "B" => std::future::pending::<()>().await,
                        // Downloaded, waiting for B's turn to pass.
                        "C" => downloaded.notify_one(),
                        _ => {}
                    }
                    Ok(prepared)
                }
            },
            |event| events.push(event),
        );
        let control = async {
            downloaded.notified().await;
            // The stop comes once A is installed.
            while noted(&applied).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            stop.stop();
        };
        let (held, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(run, control)
        })
        .await
        .expect("a stopped run ends, though B never answered");

        assert!(held.is_empty());
        assert_eq!(
            finished(&events),
            [
                installed("A"),
                not_tried("B"),
                not_tried("C"),
                not_tried("D")
            ]
        );
        assert_eq!(noted(&applied), ["A"]);
        // B's request was dropped, not left running.
        for _ in 0..100 {
            if dropped.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }

    /// GitHub goes one at a time here, so the others wait for the first: it asks LemonUp
    /// to slow down, and they are never asked for. Wago.io is not held back by that.
    #[tokio::test]
    async fn a_source_that_asks_to_slow_down_stops_only_its_own_addons() {
        let applied = Noted::default();
        let asked = Noted::default();
        let limits = SourceLimits::new(64, 1, 64, 64, 64);
        let until = time::OffsetDateTime::now_utc() + time::Duration::minutes(20);
        let mut events = Vec::new();
        run_with(
            &[github("G1"), github("G2"), wago("W1"), github("G3")],
            &limits,
            |request| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                let asked = Arc::clone(&asked);
                async move {
                    asked.lock().expect("asked").push(id.clone());
                    if id == "G1" {
                        return Err(SourceError::slow_down("slow down", Some(until)));
                    }
                    Ok(prepared)
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        // The first says why, with when GitHub may be asked again; the rest were not tried.
        assert!(
            matches!(
                &finished[0],
                (id, InstallResult::Failed(error))
                    if id == "G1" && error.kind == SourceErrorKind::SlowDown && !error.skipped
            ),
            "{finished:?}"
        );
        assert_eq!(
            finished[1..],
            [not_tried("G2"), installed("W1"), not_tried("G3")]
        );
        let mut asked = noted(&asked);
        asked.sort();
        assert_eq!(asked, ["G1", "W1"]);
        let mut started = started(&events);
        started.sort();
        assert_eq!(started, ["G1", "W1"]);
    }

    /// A source an earlier run was told to slow down by is not asked at all: the first of
    /// its addons says so, with when it ends, and the others are left untried.
    #[tokio::test]
    async fn a_source_still_paused_from_before_is_not_asked() {
        let pauses = tempdir().expect("tempdir");
        crate::source_pause::use_file(pauses.path().join("source-pauses.json"));
        let until = time::OffsetDateTime::now_utc() + time::Duration::minutes(20);
        crate::source_pause::note(
            SourceKind::Wago,
            &SourceError::slow_down("slow down", Some(until)),
        );
        let applied = Noted::default();
        let mut events = Vec::new();
        run_with(
            &[wago("W1"), github("G1"), wago("W2")],
            &SourceLimits::standard(),
            |request| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                async move {
                    assert!(id.starts_with('G'), "{id} was asked for");
                    Ok(prepared)
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        assert!(
            matches!(
                &finished[0],
                (id, InstallResult::Failed(error))
                    if id == "W1"
                        && error.kind == SourceErrorKind::SlowDown
                        && error.skipped
                        && error.retry_at.is_some()
            ),
            "{finished:?}"
        );
        assert_eq!(finished[1..], [installed("G1"), not_tried("W2")]);
        assert_eq!(started(&events), ["G1"]);
    }

    /// Wago.io goes one at a time here. It refuses the key, so its other addons are not
    /// asked for; GitHub's still install.
    #[tokio::test]
    async fn a_refused_key_stops_only_that_source() {
        let applied = Noted::default();
        let limits = SourceLimits::new(64, 64, 1, 64, 64);
        let mut events = Vec::new();
        run_with(
            &[wago("W1"), wago("W2"), github("G1")],
            &limits,
            |request| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                async move {
                    match id.as_str() {
                        "W1" => Err(SourceError::new(SourceErrorKind::KeyRejected, "refused")),
                        "W2" => panic!("W2 was asked for"),
                        _ => Ok(prepared),
                    }
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        assert!(
            matches!(
                &finished[0],
                (id, InstallResult::Failed(error))
                    if id == "W1" && error.kind == SourceErrorKind::KeyRejected
            ),
            "{finished:?}"
        );
        assert_eq!(finished[1..], [not_tried("W2"), installed("G1")]);
    }

    /// One request at a time here. Without a connection, nothing else is asked for.
    #[tokio::test]
    async fn no_connection_stops_every_addon_not_asked_for_yet() {
        let applied = Noted::default();
        let limits = SourceLimits::new(1, 64, 64, 64, 64);
        let mut events = Vec::new();
        run_with(
            &[github("A"), wago("B"), github("C")],
            &limits,
            |request| {
                let id = id_of(&request);
                async move {
                    assert_eq!(id, "A", "{id} was asked for");
                    Err(SourceError::new(SourceErrorKind::NoConnection, "offline"))
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        assert!(
            matches!(
                &finished[0],
                (id, InstallResult::Failed(error))
                    if id == "A" && error.kind == SourceErrorKind::NoConnection
            ),
            "{finished:?}"
        );
        assert_eq!(finished[1..], [not_tried("B"), not_tried("C")]);
        assert!(noted(&applied).is_empty());
    }

    /// A failure of one addon alone, even a download that panics, fails that addon only.
    #[tokio::test]
    async fn an_addon_that_fails_on_its_own_does_not_stop_the_others() {
        let applied = Noted::default();
        let mut events = Vec::new();
        run_with(
            &[github("A"), github("B"), github("C"), github("D")],
            &SourceLimits::standard(),
            |request| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                async move {
                    match id.as_str() {
                        "B" => Err(SourceError::new(SourceErrorKind::NotFound, "no such addon")),
                        "C" => panic!("the download of C panics"),
                        _ => Ok(prepared),
                    }
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        assert_eq!(finished[0], installed("A"));
        assert!(
            matches!(
                &finished[1],
                (id, InstallResult::Failed(error))
                    if id == "B" && error.kind == SourceErrorKind::NotFound
            ),
            "{finished:?}"
        );
        assert!(
            matches!(
                &finished[2],
                (id, InstallResult::Failed(error))
                    if id == "C" && error.detail == "the install stopped unexpectedly"
            ),
            "{finished:?}"
        );
        assert_eq!(finished[3], installed("D"));
    }

    #[tokio::test]
    async fn a_wago_addon_without_a_key_fails_without_a_request() {
        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let applied = Noted::default();
        let (_stop, stop_asked) = StopInstalls::new();
        let mut events = Vec::new();
        run_installs_in(
            &mut database,
            &addon_dir,
            &[wago("W1"), github("G1")],
            None,
            &SourceLimits::standard(),
            stop_asked,
            |request: PrepareInstall| {
                let id = id_of(&request);
                assert_eq!(id, "G1", "{id} was asked for");
                let prepared = installs(&id, &applied);
                async move { Ok(prepared) }
            },
            |event| events.push(event),
        )
        .await;

        let finished = finished(&events);
        assert!(
            matches!(&finished[0], (id, InstallResult::Failed(_)) if id == "W1"),
            "{finished:?}"
        );
        assert_eq!(finished[1], installed("G1"));
        assert_eq!(started(&events), ["G1"]);
    }

    /// GitHub asks a later addon of the run to slow down before an earlier one gets to ask.
    /// The one GitHub answered says so. The earlier one was never asked for because of it,
    /// so it is left untried, although its turn comes first.
    #[tokio::test]
    async fn an_addon_not_asked_for_since_a_later_one_was_told_to_slow_down_is_not_tried() {
        let applied = Noted::default();
        let until = time::OffsetDateTime::now_utc() + time::Duration::minutes(20);
        let (told_tx, told_rx) = tokio::sync::oneshot::channel::<()>();
        let (mut told_tx, mut told_rx) = (Some(told_tx), Some(told_rx));
        let mut events = Vec::new();
        run_with(
            &[github("G1"), github("G2")],
            &SourceLimits::new(64, 64, 64, 64, 64),
            |request| {
                let id = id_of(&request);
                let prepared = installs(&id, &applied);
                let (told_tx, told_rx) = if id == "G2" {
                    (told_tx.take(), None)
                } else {
                    (None, told_rx.take())
                };
                async move {
                    if let Some(told) = told_tx {
                        let _ = told.send(());
                        return Err(SourceError::slow_down("slow down", Some(until)));
                    }
                    if let Some(told) = told_rx {
                        // What an addon gets that finds its source paused.
                        told.await.expect("G2 was told");
                        return Err(SourceError::paused(SourceKind::GitHub, Some(until)));
                    }
                    Ok(prepared)
                }
            },
            &mut events,
        )
        .await;

        let finished = finished(&events);
        assert_eq!(finished[0], not_tried("G1"));
        assert!(
            matches!(
                &finished[1],
                (id, InstallResult::Failed(error))
                    if id == "G2" && error.kind == SourceErrorKind::SlowDown && !error.skipped
            ),
            "{finished:?}"
        );
    }

    /// On more than one thread, an addon can find its source paused the moment the pause is
    /// written. By then the run must already know the source asked one of its addons to slow
    /// down, so that addon is left untried.
    #[test]
    fn a_source_is_limited_in_the_run_before_its_pause_can_skip_an_addon() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .expect("runtime");
        let limits = SourceLimits::standard();
        let halts = Halts::default();
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let (answer_tx, answer_rx) = tokio::sync::oneshot::channel::<()>();
        let mut join_set = tokio::task::JoinSet::new();
        {
            let _context = runtime.enter();
            spawn_prepare(
                &mut join_set,
                &limits,
                &halts,
                &started_tx,
                0,
                SourceKind::GitHub,
                async move {
                    answer_rx.await.expect("the answer");
                    Err(SourceError::slow_down("slow down", None))
                },
            );
        }
        assert_eq!(started_rx.blocking_recv(), Some(0));

        // The pause cannot be written while this is held, so the task stops right at it.
        let writing = limits.hold_pauses();
        answer_tx.send(()).expect("the task waits");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !halts.limited_here(SourceKind::GitHub) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            halts.limited_here(SourceKind::GitHub),
            "the source was paused before the run knew it was limited"
        );
        drop(writing);

        let joined = runtime.block_on(join_set.join_next());
        assert!(
            matches!(
                &joined,
                Some(Ok((0, Turn::Prepared(Err(error))))) if error.kind == SourceErrorKind::SlowDown
            ),
            "the task ends with what the source said"
        );
        assert!(limits.skip(SourceKind::GitHub).is_some());
    }

    /// WoWInterface and TukUI addons are asked for without a key, each from its own source.
    #[tokio::test]
    async fn wowinterface_and_tukui_addons_install_in_a_run_without_a_key() {
        let targets = [
            InstallTarget {
                id: "25687".to_string(),
                from: InstallFrom::Wowinterface {
                    target: "25687".to_string(),
                },
            },
            InstallTarget {
                id: "elvui".to_string(),
                from: InstallFrom::Tukui {
                    target: "elvui".to_string(),
                },
            },
        ];
        assert_eq!(targets[0].from.source(), SourceKind::WowInterface);
        assert_eq!(targets[1].from.source(), SourceKind::Tukui);

        let temp = tempdir().expect("tempdir");
        let (addon_dir, mut database) = game(&temp);
        let applied = Noted::default();
        let (_stop, stop_asked) = StopInstalls::new();
        let mut events = Vec::new();
        run_installs_in(
            &mut database,
            &addon_dir,
            &targets,
            None,
            &SourceLimits::standard(),
            stop_asked,
            |request: PrepareInstall| {
                assert_eq!(request.wago_api_key, None);
                let prepared = installs(&id_of(&request), &applied);
                async move { Ok(prepared) }
            },
            |event| events.push(event),
        )
        .await;

        assert_eq!(finished(&events), [installed("25687"), installed("elvui")]);
    }
}
