//! Switching between your games: the Switch game sheet, adding and
//! removing a game, the header badge for another game's updates, and the
//! checks of the other games that run in the background.
//!
//! Each game is one profile with its own config, addon list and backups.
//! Switching loads the app again for the other profile, the way starting
//! LemonUp with `--profile` does, so nothing of one game leaks into another.

use lemonup_core::ProfileRoots;
use lemonup_core::profiles::{
    ProfileError, create_profile, game_name_at, list_profiles, profile_name_for,
    remember_last_used, remove_profile,
};

use super::render_dashboard::fit_spans;
use super::sheet::{SheetBody, SheetRoom, text_height};
use super::*;
use crate::update::refresh_live_update_checks;

/// The "Game" column of the sheet, at most.
const NAME_WIDTH_MAX: usize = 28;
/// The "Addons" column: "1,234 addons" and room to spare.
const ADDONS_WIDTH: usize = 14;
/// The "Updates" column: "↑12 Update ready" and room to spare.
const UPDATES_WIDTH: usize = 19;

/// One game as the sheet and the header show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GameEntry {
    /// The profile name, for `--profile`.
    pub(crate) profile: String,
    /// What users see: "Retail", "WoW Forever", or with the profile name
    /// when two games are of one version.
    pub(crate) display_name: String,
    pub(crate) flavor: Option<GameFlavor>,
    /// Addons in its list, libraries not counted; `None` when unreadable.
    pub(crate) addon_count: Option<usize>,
    /// Its addons with Update ready; `None` before any addon was checked.
    pub(crate) update_ready: Option<usize>,
    /// When an addon of it was last checked.
    pub(crate) last_checked: Option<OffsetDateTime>,
}

/// The games, the sheet's cursor and the background checks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct GamesState {
    pub(crate) games: Vec<GameEntry>,
    /// The sheet's cursor; `games.len()` is "Add another game…".
    pub(crate) selected: usize,
    /// Game rows the sheet keeps room for while it is open, so removing a
    /// game does not move it.
    pub(crate) rows_reserved: usize,
    /// The game the remove question asks about.
    pub(crate) pending_remove: Option<String>,
    /// When each other game's background check last started.
    pub(crate) attempted: HashMap<String, OffsetDateTime>,
    /// The game a background check is running for.
    pub(crate) checking: Option<String>,
    /// Setup is open to add another game.
    pub(crate) adding: bool,
    /// "Set up another game?" just said which game it couldn't set up, and the first
    /// game's scan has not reported since.
    pub(crate) setup_problem_unread: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GamesMessage {
    Open,
    Next,
    Previous,
    Choose,
    RequestRemove,
    ConfirmRemove,
    CancelRemove,
    /// A background check of another game ended.
    Checked {
        profile: String,
        result: std::result::Result<(), String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GamesAction {
    /// Reads the games again and puts the cursor on the one in use.
    Reload,
    Select(usize),
    SetPendingRemove(Option<String>),
    Switch(String),
    Remove(String),
    /// Opens setup's game step to add another game.
    StartAdd,
    /// Sets up the install at this AddOns folder as a new game, then
    /// switches to it.
    Create(PathBuf),
    /// Leaves "Set up another game?": sets up the installs at these AddOns
    /// folders as games (none when it was skipped) and shows the addon
    /// list of the game Setup set up first.
    SetUpMore(Vec<PathBuf>),
    StartCheck(String),
    CheckFinished {
        profile: String,
        result: std::result::Result<(), String>,
    },
}

/// A background check's end, sent on the channel that outlives a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OtherGameChecked {
    pub(crate) profile: String,
    pub(crate) result: std::result::Result<(), String>,
}

/// The games that are set up, and `current` even when it is not yet.
/// `None` when the list of games can't be read; the caller keeps what it
/// had.
pub(crate) fn read_games(roots: &ProfileRoots, current: &str) -> Option<Vec<GameEntry>> {
    let summaries = list_profiles(roots).ok()?;
    Some(
        summaries
            .into_iter()
            .filter(|summary| summary.addon_dir.is_some() || summary.name == current)
            .map(|summary| {
                let addons = roots
                    .paths(&summary.name)
                    .ok()
                    .and_then(|paths| StateDatabase::read_addons(&paths.state_db_file).ok());
                let (update_ready, last_checked) =
                    addons.as_deref().map(update_counts).unwrap_or((None, None));
                GameEntry {
                    profile: summary.name,
                    display_name: summary.display_name,
                    flavor: summary.flavor,
                    addon_count: summary.addon_count,
                    update_ready,
                    last_checked,
                }
            })
            .collect(),
    )
}

/// How many addons have Update ready (`None` while none was checked), and
/// when one was last checked.
fn update_counts(addons: &[AddonRecord]) -> (Option<usize>, Option<OffsetDateTime>) {
    let last_checked = addons
        .iter()
        .filter_map(|addon| addon.last_checked_at)
        .max();
    let ready = addons
        .iter()
        .filter(|addon| {
            addon.source != SourceKind::Manual
                && crate::update::determine_update_status(addon).0 == UpdateStatus::UpdateAvailable
        })
        .count();
    (last_checked.map(|_| ready), last_checked)
}

/// Checks every addon of another game, the way `lemonup check` does, and
/// writes the results to that game's own addon list. When the game moved to
/// a new expansion since its list was read, its AddOns folder is read again
/// first. It never updates, links or touches a file of the game, and writes
/// nothing unless the list is tied to the game's AddOns folder.
pub(crate) async fn check_other_game(
    paths: AppPaths,
    wago_env_key: Option<String>,
) -> std::result::Result<(), String> {
    let store = ConfigStore::for_profile(&paths);
    // Never writes the settings all games share: the game in use may be saving them.
    let config = match store
        .load_without_writing()
        .map_err(|error| error.to_string())?
    {
        ConfigLoad::Loaded(config) => config,
        ConfigLoad::Missing(_) => return Err("it isn't set up".to_string()),
    };
    let addon_dir = config
        .addon_dir
        .clone()
        .ok_or_else(|| "it has no AddOns folder".to_string())?;
    validate_addons_path(&addon_dir)?;
    if StateDatabase::read_bound_addon_dir(&paths.state_db_file)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        return Err("its addon list isn't tied to an AddOns folder yet".to_string());
    }
    let mut database = StateDatabase::open(&paths.state_db_file).map_err(|e| e.to_string())?;
    if let BindingCheck::Mismatch(mismatch) = check_addon_dir_binding(
        &database,
        &paths.profile,
        Some(&addon_dir),
        &addon_dir,
        false,
    )
    .map_err(|error| error.to_string())?
    {
        return Err(mismatch.to_string());
    }
    // What this check saves is for the game the install reports now.
    lemonup_core::binding::note_game_in_use(&database, &addon_dir)
        .map_err(|error| error.to_string())?;
    // As a check of the game in use does: the rows follow the folder to its new game first,
    // so the games list counts what this check finds for that game.
    let installed = database.list_addons().map_err(|e| e.to_string())?;
    rescan_when_the_game_moved_on(&paths.state_db_file, &addon_dir, &installed)?;
    let key = wago_api_key_in_use(config.wago_api_key.clone(), wago_env_key);
    refresh_live_update_checks(&mut database, &[], key.as_deref(), Some(&addon_dir), |_| {})
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

impl App {
    /// The game in use, as the list of games names it.
    pub(super) fn current_game(&self) -> Option<&GameEntry> {
        self.games
            .games
            .iter()
            .find(|game| game.profile == self.runtime.profile_name)
    }

    /// The name the header gives the game in use: its name in the list of
    /// games once its version is known, else what its folder says.
    pub(super) fn current_game_name(&self) -> String {
        match self.current_game() {
            Some(game) if game.flavor.is_some() => game.display_name.clone(),
            _ => self.game_client_label(),
        }
    }

    /// Why switching games has to wait: a job that changes this game's
    /// addons or files is running.
    pub(super) fn switch_busy_note(&self) -> Option<&'static str> {
        if self.dashboard.update_in_progress() || self.dashboard.job_is_update {
            Some("Wait for the update to finish first.")
        } else if self.dashboard_job_running().is_some() {
            Some("Wait for the check to finish first.")
        } else if self.install_running() {
            Some("Wait for the install to finish first.")
        } else if self.delete_in_progress {
            Some("Wait for the delete to finish first.")
        } else if self.undo_delete_in_progress {
            Some("Wait for the undo to finish first.")
        } else if self.toc_apply_running {
            Some("Wait for the .toc change to finish first.")
        } else if self.import_running {
            Some("Wait for the import to finish first.")
        } else if self.backup_pane.in_progress {
            Some("Wait for the backup to finish first.")
        } else if self.find.linking || self.find.looking() || !self.find.replacements.is_empty() {
            Some("Wait for the find to finish first.")
        } else {
            None
        }
    }

    /// Why `profile` can't be removed now: a check of it is running, or an import is
    /// running in the game in use.
    fn remove_busy_note(&self, profile: &str, name: &str) -> Option<String> {
        if self.games.checking.as_deref() == Some(profile) {
            Some(format!("Wait for the check of {name} to finish first."))
        } else if self.import_running {
            Some("Wait for the import to finish first.".to_string())
        } else {
            None
        }
    }

    fn games_note(&self, kind: StatusKind, text: &str) -> AppAction {
        AppAction::SetStatus(self.dashboard_status_for(kind, DetailMode::Games, text))
    }

    pub(super) fn games_messages_for_key(&self, key: KeyEvent) -> Option<Vec<AppMessage>> {
        if self.dashboard.detail_mode != DetailMode::Games {
            return None;
        }
        let message = match key.code {
            KeyCode::Down | KeyCode::Char('j') => GamesMessage::Next,
            KeyCode::Up | KeyCode::Char('k') => GamesMessage::Previous,
            KeyCode::Enter => GamesMessage::Choose,
            KeyCode::Char('x') => GamesMessage::RequestRemove,
            _ => return None,
        };
        Some(vec![AppMessage::Games(message)])
    }

    pub(super) fn games_actions(&self, message: GamesMessage) -> Vec<AppAction> {
        let games = &self.games.games;
        let choices = games.len() + 1;
        let selected = self.games.selected.min(games.len());
        match message {
            GamesMessage::Open => match self.switch_busy_note() {
                Some(note) => vec![self.games_note(StatusKind::Note, note)],
                None => vec![
                    AppAction::Games(GamesAction::Reload),
                    AppAction::SetDetailMode(DetailMode::Games),
                ],
            },
            GamesMessage::Next => vec![AppAction::Games(GamesAction::Select(
                (selected + 1) % choices,
            ))],
            GamesMessage::Previous => vec![AppAction::Games(GamesAction::Select(
                (selected + choices - 1) % choices,
            ))],
            GamesMessage::Choose => {
                if let Some(note) = self.switch_busy_note() {
                    return vec![self.games_note(StatusKind::Note, note)];
                }
                let Some(game) = games.get(selected) else {
                    return vec![AppAction::Games(GamesAction::StartAdd)];
                };
                if game.profile == self.runtime.profile_name {
                    return vec![AppAction::SetDetailMode(DetailMode::Overview)];
                }
                if self.games.checking.as_deref() == Some(game.profile.as_str()) {
                    return vec![self.games_note(
                        StatusKind::Note,
                        &format!(
                            "Wait for the check of {} to finish first.",
                            game.display_name
                        ),
                    )];
                }
                vec![AppAction::Games(GamesAction::Switch(game.profile.clone()))]
            }
            GamesMessage::RequestRemove => {
                let Some(game) = games.get(selected) else {
                    return vec![];
                };
                let name = &game.display_name;
                if game.profile == self.runtime.profile_name {
                    vec![self.games_note(
                        StatusKind::Note,
                        &format!("{name} is the game in use. Switch to another game to remove it."),
                    )]
                } else if game.profile == DEFAULT_PROFILE {
                    vec![self.games_note(
                        StatusKind::Note,
                        &format!(
                            "{name} can't be removed: LemonUp commands without --profile use it."
                        ),
                    )]
                } else if let Some(note) = self.remove_busy_note(&game.profile, name) {
                    vec![self.games_note(StatusKind::Note, &note)]
                } else {
                    vec![AppAction::Games(GamesAction::SetPendingRemove(Some(
                        game.profile.clone(),
                    )))]
                }
            }
            GamesMessage::ConfirmRemove => match self.games.pending_remove.clone() {
                // A check may have started while the question was open.
                Some(profile) => {
                    match self.remove_busy_note(&profile, &self.game_display_name(&profile)) {
                        Some(note) => vec![
                            AppAction::Games(GamesAction::SetPendingRemove(None)),
                            self.games_note(StatusKind::Note, &note),
                        ],
                        None => vec![
                            AppAction::Games(GamesAction::SetPendingRemove(None)),
                            AppAction::Games(GamesAction::Remove(profile)),
                        ],
                    }
                }
                None => vec![],
            },
            GamesMessage::CancelRemove => {
                vec![AppAction::Games(GamesAction::SetPendingRemove(None))]
            }
            GamesMessage::Checked { profile, result } => {
                vec![AppAction::Games(GamesAction::CheckFinished {
                    profile,
                    result,
                })]
            }
        }
    }

    pub(super) fn apply_games(&mut self, action: GamesAction) {
        match action {
            GamesAction::Reload => {
                self.reload_games();
                self.games.selected = self
                    .games
                    .games
                    .iter()
                    .position(|game| game.profile == self.runtime.profile_name)
                    .unwrap_or(0);
                self.games.rows_reserved = self.games.games.len();
            }
            GamesAction::Select(index) => self.games.selected = index,
            GamesAction::SetPendingRemove(profile) => self.games.pending_remove = profile,
            GamesAction::Switch(profile) => {
                let name = self.game_display_name(&profile);
                if let Err(error) = self.switch_game(&profile) {
                    let status = self.games_note(
                        StatusKind::Problem,
                        &format!("Couldn't open {name}: {error}"),
                    );
                    self.apply(status);
                }
            }
            GamesAction::Remove(profile) => {
                let name = self.game_display_name(&profile);
                let status = match remove_profile(&self.roots, &profile, &self.runtime.profile_name)
                {
                    Ok(removed) => {
                        self.reload_games();
                        self.games.attempted.remove(&profile);
                        self.games.selected = self.games.selected.min(self.games.games.len());
                        self.games_note(
                            StatusKind::Done,
                            &format!(
                                "Removed {name} from LemonUp. Its backups stay in {}.",
                                friendly_path(&removed.backups_dir)
                            ),
                        )
                    }
                    Err(error) => self.games_note(
                        StatusKind::Problem,
                        &format!("Couldn't remove {name}: {error}"),
                    ),
                };
                self.apply(status);
            }
            GamesAction::StartAdd => self.start_adding_game(),
            GamesAction::Create(addon_dir) => self.create_game(&addon_dir),
            GamesAction::SetUpMore(addon_dirs) => self.set_up_more_games(&addon_dirs),
            GamesAction::StartCheck(profile) => {
                let Ok(paths) = self.roots.paths(&profile) else {
                    return;
                };
                self.games
                    .attempted
                    .insert(profile.clone(), OffsetDateTime::now_utc());
                self.games.checking = Some(profile.clone());
                let sender = self.games_tx.clone();
                let env_key = self.wago_env_key.clone();
                tokio::spawn(async move {
                    let result = check_other_game(paths, env_key).await;
                    let _ = sender.send(OtherGameChecked { profile, result });
                });
            }
            GamesAction::CheckFinished { profile, result } => {
                if self.games.checking.as_deref() == Some(profile.as_str()) {
                    self.games.checking = None;
                }
                match result {
                    // A check that wrote results: read that game's counts again.
                    Ok(()) => self.reload_games(),
                    // A failed check keeps the counts that game had.
                    Err(error) => {
                        tracing::warn!(%error, %profile, "background check of another game failed");
                    }
                }
            }
        }
    }

    /// Reads the games again; a list that can't be read keeps the old one.
    pub(super) fn reload_games(&mut self) {
        if let Some(games) = read_games(&self.roots, &self.runtime.profile_name) {
            self.games.games = games;
        }
    }

    fn game_display_name(&self, profile: &str) -> String {
        self.games
            .games
            .iter()
            .find(|game| game.profile == profile)
            .map(|game| game.display_name.clone())
            .unwrap_or_else(|| profile.to_string())
    }

    /// Loads the app again for `profile`: its settings, addon list,
    /// backups and folder, the way `lemonup --profile` starts. The settings
    /// all games share come along by themselves; the background checks
    /// carry on. Only called while nothing runs that changes this game.
    pub(super) fn switch_game(&mut self, profile: &str) -> std::result::Result<(), String> {
        let paths = self
            .roots
            .paths(profile)
            .map_err(|error| error.to_string())?;
        paths.ensure().map_err(|error| error.to_string())?;
        let guarded = if profile == DEFAULT_PROFILE {
            Vec::new()
        } else {
            let default_paths = self
                .roots
                .paths(DEFAULT_PROFILE)
                .map_err(|error| error.to_string())?;
            crate::guarded_dirs_of(&default_paths).map_err(|error| error.to_string())?
        };
        let runtime =
            AppRuntime::new(profile.to_string(), None, guarded).with_display(self.runtime.display);
        let mut next = App::bootstrap(paths, runtime).map_err(|error| error.to_string())?;
        next.games.attempted = std::mem::take(&mut self.games.attempted);
        next.games.checking = self.games.checking.take();
        std::mem::swap(&mut next.games_tx, &mut self.games_tx);
        std::mem::swap(&mut next.games_rx, &mut self.games_rx);
        self.keep_newer_lemonup(&mut next);
        next.last_frame_width = self.last_frame_width;
        if let Err(error) = remember_last_used(&self.roots, profile) {
            tracing::warn!(%error, "couldn't remember the last used game");
        }
        *self = next;
        let name = self.current_game_name();
        let status = self.games_note(StatusKind::Done, &format!("Switched to {name}."));
        self.apply(status);
        Ok(())
    }

    /// AddOns folders of the games already set up, which adding a game
    /// does not offer again.
    pub(super) fn set_up_addon_dirs(&self) -> Vec<PathBuf> {
        list_profiles(&self.roots)
            .map(|summaries| {
                summaries
                    .into_iter()
                    .filter_map(|summary| summary.addon_dir)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Creates the AddOns folder of a game never started, once Setup has it
    /// confirmed. The AddOns folder of a game LemonUp already set up is never
    /// made again: it went missing (moved, renamed, or reset), and an empty
    /// one in its place would empty that game's addon list.
    pub(super) fn create_new_addons_dir(
        &self,
        addon_dir: &Path,
    ) -> std::result::Result<(), String> {
        if addon_dir.is_dir() {
            return Ok(());
        }
        if addon_dir.exists() {
            return Err(format!(
                "this isn't a game's AddOns folder (path is not a directory: {}).",
                addon_dir.display()
            ));
        }
        // Never on a guess: a game whose settings or addon list can't be read
        // may be the one using this folder.
        let unreadable =
            |error: String| format!("couldn't check which games use this AddOns folder ({error}).");
        let games = list_profiles(&self.roots).map_err(|error| unreadable(error.to_string()))?;
        if let Some(problem) = games.iter().find_map(|game| game.problem.clone()) {
            return Err(unreadable(problem));
        }
        let mut used = Vec::new();
        for game in &games {
            let paths = self
                .roots
                .paths(&game.name)
                .map_err(|error| unreadable(error.to_string()))?;
            let bound = StateDatabase::read_bound_addon_dir(&paths.state_db_file)
                .map_err(|error| unreadable(error.to_string()))?;
            let configured = match ConfigStore::for_profile(&paths)
                .load_without_writing()
                .map_err(|error| unreadable(error.to_string()))?
            {
                ConfigLoad::Loaded(config) => config.addon_dir,
                ConfigLoad::Missing(_) => None,
            };
            used.extend(
                bound
                    .into_iter()
                    .chain(configured)
                    .map(|folder| (game.display_name.clone(), folder)),
            );
        }
        let this_game = self.game_display_name(&self.runtime.profile_name);
        let bound = StateDatabase::read_bound_addon_dir(&self.state_db_file)
            .map_err(|error| unreadable(error.to_string()))?;
        used.extend(
            bound
                .into_iter()
                .chain(self.config_pane.persisted.addon_dir.clone())
                .map(|folder| (this_game.clone(), folder)),
        );
        // One AddOns folder per game version: another spelling of it in the
        // same `_retail_` or `_forever_` folder is the same game's.
        let same_game_version = |folder: &Path| {
            lemonup_core::paths::same_addons_folder(folder, addon_dir)
                || matches!(
                    (folder.ancestors().nth(2), addon_dir.ancestors().nth(2)),
                    (Some(used), Some(wanted))
                        if lemonup_core::paths::same_addons_folder(used, wanted)
                )
        };
        let user = used
            .into_iter()
            .find(|(_, folder)| same_game_version(folder));
        if let Some((game, _)) = user {
            return Err(format!(
                "{game} uses this AddOns folder, and it is missing. If you moved or renamed it, put it back."
            ));
        }
        lemonup_core::create_missing_addons_dir(addon_dir)
            .map_err(|error| {
                format!(
                    "couldn't create the AddOns folder ({error}). Start the game once to make it, then try again."
                )
            })?;
        if !addon_dir.is_dir() {
            let reason = lemonup_core::validate_addons_location(addon_dir)
                .err()
                .unwrap_or_else(|| "it changed on disk".to_string());
            // The reason can be whole sentences, which bring their own period.
            return Err(format!(
                "this isn't a game's AddOns folder ({}).",
                reason.trim_end_matches('.')
            ));
        }
        Ok(())
    }

    /// Setup's game step, without the welcome, to pick another install.
    fn start_adding_game(&mut self) {
        self.shell_mode = ShellMode::Onboarding;
        self.dashboard.detail_mode = DetailMode::Overview;
        self.shell_ui.overlay.active = None;
        self.config_pane.edit = None;
        let mut config = self.config_pane.draft.clone();
        config.addon_dir = None;
        self.onboarding = OnboardingState::from_config(config);
        self.games.adding = true;
    }

    /// Leaves setup that was adding a game, back to the sheet, with nothing
    /// created.
    pub(super) fn cancel_adding_game(&mut self) {
        self.games.adding = false;
        self.onboarding = self.onboarding.set_quit_question(false);
        self.ui_theme = self.look_theme(&self.config_pane.draft);
        self.shell_mode = ShellMode::Dashboard;
        self.apply(AppAction::Games(GamesAction::Reload));
        self.apply(AppAction::SetDetailMode(DetailMode::Games));
    }

    /// Sets up the install at `addon_dir` as a new game and opens it. A
    /// second install of one version gets a numbered name.
    fn create_game(&mut self, addon_dir: &Path) {
        if let Err(error) = self.create_new_addons_dir(addon_dir) {
            self.onboarding = self
                .onboarding
                .with_problem(format!("LemonUp couldn't add this game: {error}"));
            return;
        }
        match create_numbered_profile(&self.roots, addon_dir) {
            Ok(profile) => {
                self.games.adding = false;
                if let Err(error) = self.switch_game(&profile) {
                    self.shell_mode = ShellMode::Dashboard;
                    let status = self.games_note(
                        StatusKind::Problem,
                        &format!("The game was added, but LemonUp couldn't open it: {error}"),
                    );
                    self.apply(status);
                }
            }
            Err(error) => {
                self.onboarding = self
                    .onboarding
                    .with_problem(format!("LemonUp couldn't add this game: {error}"));
            }
        }
    }

    /// Whether "Set up another game?" may offer the game at `addons_dir`: one this game
    /// may use, on a game version LemonUp can set up.
    fn can_offer_game(&self, addons_dir: &Path) -> bool {
        !self.is_guarded_path(addons_dir) && GameFlavor::detect_from_path(addons_dir).is_some()
    }

    /// The other games Setup offers once the one at `chosen` is set up: the
    /// installs its search found, in the order it listed them, that no game
    /// uses yet and this game may use. None when Setup is only adding a
    /// game, which picks one game already.
    pub(super) fn more_games_to_offer(&self, chosen: &Path) -> Vec<FoundInstall> {
        if self.games.adding {
            return Vec::new();
        }
        let OnboardingPhase::Found(found) = &self.onboarding.phase else {
            return Vec::new();
        };
        // Games that can't be listed are not games "not set up yet": nothing is offered.
        let Ok(profiles) = list_profiles(&self.roots) else {
            return Vec::new();
        };
        if profiles.iter().any(|profile| profile.problem.is_some()) {
            return Vec::new();
        }
        found
            .installs
            .iter()
            .filter(|install| {
                let dir = &install.addons_dir;
                !lemonup_core::paths::same_addons_folder(dir, chosen)
                    && self.can_offer_game(dir)
                    && !profiles
                        .iter()
                        .filter_map(|profile| profile.addon_dir.as_deref())
                        .any(|used| lemonup_core::paths::same_addons_folder(used, dir))
            })
            .cloned()
            .collect()
    }

    /// Whether Setup's search found a game besides the one chosen that
    /// "Set up another game?" may offer, so finishing may ask it first. It
    /// doesn't read which games are set up, so one that is counts too: the key
    /// line only promises the addon list when nothing can come before it.
    /// Setup run again never asks.
    pub(super) fn setup_found_more_games(&self) -> bool {
        if self.setup_is_rerun() {
            return false;
        }
        let (OnboardingPhase::Found(found), Some(chosen)) =
            (&self.onboarding.phase, &self.onboarding.draft.addon_dir)
        else {
            return false;
        };
        found.installs.iter().any(|install| {
            !lemonup_core::paths::same_addons_folder(&install.addons_dir, chosen)
                && self.can_offer_game(&install.addons_dir)
        })
    }

    /// How many other games step 1 may say can be set up right after the one
    /// picked: only on a first setup with no other game set up yet, counting
    /// the found games "Set up another game?" may offer. None while a folder
    /// is still to be typed ("Somewhere else…"), which replaces what was
    /// found. When in doubt it is none, and step 1 only says the others can
    /// be added later.
    pub(super) fn games_to_set_up_right_after(
        &self,
        found: &crate::onboarding::FoundState,
    ) -> usize {
        let Some(picked) = found.selected_install() else {
            return 0;
        };
        // A game whose list was for another folder moves to the one picked, and says where
        // its old list went: no question comes before that message.
        let moves = self.list_made_for.as_deref().is_some_and(|bound| {
            !lemonup_core::paths::same_addons_folder(bound, &picked.addons_dir)
        });
        if self.setup_is_rerun()
            || moves
            || self
                .games
                .games
                .iter()
                .any(|game| game.profile != self.runtime.profile_name)
        {
            return 0;
        }
        found
            .installs
            .iter()
            .enumerate()
            .filter(|(index, install)| {
                *index != found.selected && self.can_offer_game(&install.addons_dir)
            })
            .count()
    }

    /// After the first game's setup was saved: asks "Set up another game?"
    /// about `installs`, the other games found that no game uses yet. The
    /// first game's addon list is read once the question is answered.
    pub(super) fn ask_about_more_games(&mut self, installs: Vec<FoundInstall>) {
        if installs.is_empty() {
            return;
        }
        self.onboarding = self.onboarding.offer_more_games(installs);
        self.shell_mode = ShellMode::Onboarding;
    }

    /// Reads the addon list of the game Setup just saved at `addon_dir`.
    pub(super) fn start_setup_scan(&mut self, addon_dir: &Path) {
        if tokio::runtime::Handle::try_current().is_ok() {
            self.apply(AppAction::StartAddonScan(addon_dir.to_path_buf()));
        } else {
            self.scan_state = ScanState::Pending;
            self.status_line = self.dashboard_status_for(
                StatusKind::Done,
                self.dashboard.detail_mode,
                &format!(
                    "saved onboarding config {} | scan queued",
                    addon_dir.display()
                ),
            );
        }
    }

    /// Leaves "Set up another game?" for the first game's addon list, after
    /// setting up the games at `addon_dirs` (none when it was skipped). They
    /// take the shared settings Setup just saved. The first game stays as it
    /// is whatever happens here; the status line names the games added and
    /// any that couldn't be.
    fn set_up_more_games(&mut self, addon_dirs: &[PathBuf]) {
        if self.onboarding.more_games.is_none() {
            return;
        }
        self.onboarding = self.onboarding.close_more_games();
        self.shell_mode = ShellMode::Dashboard;
        // The first game's list was waiting for this answer. Its scan reports after
        // the line below: a warning from it takes the place of "Also set up", but not of
        // a game that couldn't be set up.
        if let Some(first) = self.effective_addon_dir.clone() {
            self.start_setup_scan(&first);
        }
        if addon_dirs.is_empty() {
            return;
        }
        let mut added = Vec::new();
        let mut failed = Vec::new();
        for addon_dir in addon_dirs {
            let name = game_name_at(addon_dir, GameFlavor::for_addons_dir(addon_dir));
            let created = self.create_new_addons_dir(addon_dir).and_then(|()| {
                create_numbered_profile(&self.roots, addon_dir).map_err(|error| error.to_string())
            });
            match created {
                Ok(_) => added.push(name),
                Err(error) => failed.push((name, error)),
            }
        }
        if !added.is_empty() {
            self.reload_games();
        }
        // The games are named while the line fits the status line at 80 columns beside the
        // list's position: one or two, unless test clients make the names long. Otherwise
        // they are counted.
        let named = format!("Also set up {}.", list_names(&added));
        let also = match added.len() {
            0 => None,
            1 | 2 if named.chars().count() + SWITCH_HINT.len() < STATUS_ROOM => Some(named),
            count => Some(format!("Also set up {count} games.")),
        };
        let status: (StatusKind, String) = match failed.as_slice() {
            [] => (
                StatusKind::Done,
                format!("{} {SWITCH_HINT}", also.unwrap_or_default()),
            ),
            // What failed and what to do come first, the reasons last: the end of a long
            // line is cut.
            failed => {
                let names = failed
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>();
                // One name fits beside the list's position at 80 columns, unless it is a
                // long test client's; more are counted.
                let head = match names.as_slice() {
                    [name] => {
                        let named =
                            format!("LemonUp couldn't set up {name} (add it later with p).");
                        if named.chars().count() <= STATUS_ROOM {
                            named
                        } else {
                            "LemonUp couldn't set up a game (add it later with p).".to_string()
                        }
                    }
                    more => format!(
                        "LemonUp couldn't set up {} games (add them later with p).",
                        more.len()
                    ),
                };
                let reasons = failed
                    .iter()
                    .map(|(name, error)| format!("{name}: {}", as_sentence(error)));
                (
                    StatusKind::Problem,
                    std::iter::once(head)
                        .chain(also)
                        .chain(reasons)
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            }
        };
        self.games.setup_problem_unread = status.0 == StatusKind::Problem;
        let status = self.dashboard_status_for(status.0, self.dashboard.detail_mode, &status.1);
        self.apply(AppAction::SetStatus(status));
    }

    /// The question `x` asks, while it is open.
    pub(super) fn remove_game_question(&self) -> Option<dialog::Question> {
        let profile = self.games.pending_remove.as_deref()?;
        let backups = self
            .roots
            .paths(profile)
            .map(|paths| friendly_path(&paths.backup_root()))
            .unwrap_or_default();
        Some(dialog::Question::RemoveGame {
            game: self.game_display_name(profile),
            backups,
        })
    }

    /// The other game a background check is due for at `now`, if any: one
    /// at a time, at the "Check other games" interval, and never while this
    /// game checks, updates or changes its files.
    pub(super) fn other_game_check_due(&self, now: OffsetDateTime) -> Option<String> {
        let interval = self.config_pane.draft.check_other_games.interval()?;
        if self.shell_mode != ShellMode::Dashboard
            || self.games.checking.is_some()
            || self.switch_busy_note().is_some()
            || self.auto_check_in_progress
        {
            return None;
        }
        let interval = Duration::try_from(interval).ok()?;
        self.games
            .games
            .iter()
            .filter(|game| game.profile != self.runtime.profile_name && game.flavor.is_some())
            // A game being removed is never checked: the removal waits for a check.
            .filter(|game| self.games.pending_remove.as_deref() != Some(game.profile.as_str()))
            .find(|game| {
                let last = game
                    .last_checked
                    .into_iter()
                    .chain(self.games.attempted.get(&game.profile).copied())
                    .max();
                last.is_none_or(|last| now - last >= interval)
            })
            .map(|game| game.profile.clone())
    }

    /// The header's word on other games with updates: "Retail: ↑3 Update
    /// ready", or "Retail ↑3" when narrow.
    pub(super) fn other_games_badge(&self, wide: bool) -> Vec<Span<'static>> {
        let roles = self.ui_theme.roles;
        let mut spans = Vec::new();
        for game in &self.games.games {
            let ready = game.update_ready.unwrap_or(0);
            if game.profile == self.runtime.profile_name || ready == 0 {
                continue;
            }
            let amber = Style::default()
                .fg(roles.amber)
                .add_modifier(Modifier::BOLD);
            spans.push(Span::raw("   "));
            if wide {
                spans.push(Span::styled(
                    format!("{}: ", game.display_name),
                    roles.muted,
                ));
                spans.push(Span::styled(format!("↑{ready} Update ready"), amber));
            } else {
                spans.push(Span::styled(format!("{} ", game.display_name), roles.muted));
                spans.push(Span::styled(format!("↑{ready}"), amber));
            }
        }
        spans
    }

    /// The Switch game sheet: one row per game with its addons and updates,
    /// then "Add another game…", and what enter does on the row under the
    /// cursor. It keeps room for every game it opened with, so removing one
    /// does not move it.
    pub(super) fn games_sheet_body(&self, room: &SheetRoom) -> SheetBody<'static> {
        let width = room.width;
        let roles = self.ui_theme.roles;
        let muted = roles.muted;
        let games = &self.games.games;
        let selected = self.games.selected.min(games.len());
        let intro = vec![Line::from(Span::styled(
            "Each game has its own addon list, backups and game folder.",
            muted,
        ))];
        let footer = vec![Line::from(""), self.games_hint_line(selected, width)];
        let rows = u16::try_from(self.games.rows_reserved.max(games.len())).unwrap_or(u16::MAX);
        let mut body = SheetBody::new();
        body.reserve(
            text_height(&intro, width)
                .saturating_add(rows)
                .saturating_add(4)
                .saturating_add(text_height(&footer, width)),
        );
        let name_width = games
            .iter()
            .map(|game| game.display_name.chars().count() + 2)
            .max()
            .unwrap_or(0)
            .clamp(12, NAME_WIDTH_MAX);
        body.text(intro).gap(1);
        body.text(vec![Line::from(Span::styled(
            format!(
                "  {:<name_width$}{:<ADDONS_WIDTH$}Updates",
                "Game", "Addons"
            ),
            muted.add_modifier(Modifier::BOLD),
        ))]);
        for (index, game) in games.iter().enumerate() {
            body.text(vec![self.games_row_line(
                game,
                index == selected,
                name_width,
            )])
            .list_row(index, index == selected);
        }
        let add_selected = selected == games.len();
        let mut add_style = Style::default().fg(roles.text);
        if add_selected {
            add_style = add_style.add_modifier(Modifier::BOLD);
        }
        body.text(vec![Line::from(vec![
            Span::styled(
                if add_selected { "▌ " } else { "  " },
                Style::default().fg(roles.lemon),
            ),
            Span::styled("Add another game…", add_style),
        ])])
        .list_row(games.len(), add_selected);
        body.footer(footer);
        body
    }

    fn games_row_line(&self, game: &GameEntry, selected: bool, name_width: usize) -> Line<'static> {
        let roles = self.ui_theme.roles;
        let in_use = game.profile == self.runtime.profile_name;
        let mut name_style = Style::default().fg(roles.text);
        if selected {
            name_style = name_style.add_modifier(Modifier::BOLD);
        }
        let name = truncate_text(&game.display_name, name_width.saturating_sub(2));
        let addons = match game.addon_count {
            Some(count) => addon_count_label(count),
            None => "couldn't read".to_string(),
        };
        // The game in use counts from the list on screen.
        let update_ready = if in_use {
            let checked = self
                .dashboard
                .items
                .iter()
                .any(|item| item.last_checked_at.is_some());
            checked.then(|| self.dashboard.update_ready_folders().len())
        } else {
            game.update_ready
        };
        let updates = match update_ready {
            Some(0) => Span::styled(
                format!("{:<UPDATES_WIDTH$}", "Up to date"),
                Style::default().fg(roles.green),
            ),
            Some(count) => Span::styled(
                format!("{:<UPDATES_WIDTH$}", format!("↑{count} Update ready")),
                Style::default()
                    .fg(roles.amber)
                    .add_modifier(Modifier::BOLD),
            ),
            None => Span::styled(
                format!("{:<UPDATES_WIDTH$}", "Not checked yet"),
                roles.muted,
            ),
        };
        let mut spans = vec![
            Span::styled(
                if selected { "▌ " } else { "  " },
                Style::default().fg(roles.lemon),
            ),
            Span::styled(format!("{name:<name_width$}"), name_style),
            Span::styled(
                format!("{addons:<ADDONS_WIDTH$}"),
                Style::default().fg(roles.text),
            ),
            updates,
        ];
        if in_use {
            spans.push(Span::styled("current", roles.muted));
        }
        Line::from(spans)
    }

    /// What the keys do on the row under the cursor.
    fn games_hint_line(&self, selected: usize, width: u16) -> Line<'static> {
        let roles = self.ui_theme.roles;
        let muted = roles.muted;
        let key = |label: &'static str| {
            Span::styled(
                label,
                Style::default().fg(roles.blue).add_modifier(Modifier::BOLD),
            )
        };
        let spans = match self.games.games.get(selected) {
            None => vec![key("enter"), Span::styled(" add another game", muted)],
            Some(game) if game.profile == self.runtime.profile_name => {
                vec![Span::styled("This is your current game", muted)]
            }
            Some(game) if game.profile == DEFAULT_PROFILE => {
                vec![key("enter"), Span::styled(" select game", muted)]
            }
            Some(_) => vec![
                key("enter"),
                Span::styled(" select game, ", muted),
                key("x"),
                Span::styled(" remove from LemonUp", muted),
            ],
        };
        Line::from(fit_spans(spans, usize::from(width)))
    }
}

/// `text` ending as a sentence does, so another can follow it.
fn as_sentence(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// What the status line says after the games Setup also set up.
const SWITCH_HINT: &str = "Press p to switch.";

/// The room a sentence has on the status line at 80 columns, beside the position in a list
/// of hundreds of addons ("120 of 120").
const STATUS_ROOM: usize = 65;

/// "Retail", "Retail and Classic Era", "Retail, MoP Classic and Classic Era".
fn list_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Creates a game for `addon_dir` named after its client folder (`retail`,
/// `classic_era`), or `retail-2` and on when that name is taken.
fn create_numbered_profile(
    roots: &ProfileRoots,
    addon_dir: &Path,
) -> std::result::Result<String, ProfileError> {
    let base = profile_name_for(addon_dir).unwrap_or_else(|| "game".to_string());
    let mut last_error = None;
    for number in 1..=9 {
        let name = if number == 1 {
            base.to_string()
        } else {
            format!("{base}-{number}")
        };
        match create_profile(roots, addon_dir, Some(&name)) {
            Ok(created) => return Ok(created.paths.profile),
            Err(ProfileError::NameTaken(taken)) => {
                last_error = Some(ProfileError::NameTaken(taken));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or(ProfileError::NameTaken(base.to_string())))
}
