//! Classifies the install/search overlay input and runs non-Wago direct installs.
//!
//! The overlay query box is the single install entry point: GitHub repo URLs, WoWInterface
//! addon pages and the canonical TukUI targets install directly through the same provider
//! functions the `install-github` / `install-wowinterface` / `install-tukui` CLI commands
//! call, while Wago URLs and plain text keep the existing Wago flow.

use std::path::Path;

use lemonup_core::StateDatabase;

use lemonup_core::known_addons::{KnownAddon, KnownSource, matching_known_addons};
use lemonup_core::{GameFlavor, SourceKind};

use super::{
    AddonScanOutcome, App, AppAction, DashboardItem, DetailMode, PendingWagoInstallRequest,
    SearchPaneState, StatusKind, WagoInstallSource, sync_dashboard_state,
};
use crate::github::{install_github_addon_checked, parse_github_target};
use crate::source_error::SourceError;
use crate::tukui::{install_tukui_addon_checked, parse_tukui_target};
use crate::wago::parse_wago_target;
use crate::wowinterface::{install_wowinterface_addon_checked, parse_wowinterface_target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectInstallProvider {
    Github,
    Wowinterface,
    Tukui,
}

impl DirectInstallProvider {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Wowinterface => "WoWInterface",
            Self::Tukui => "TukUI",
        }
    }
}

/// A non-Wago install target, already normalized by the provider parser the CLI uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectInstallRequest {
    pub(super) provider: DirectInstallProvider,
    /// Exactly what the matching CLI value parser yields: the canonical GitHub repo URL,
    /// the WoWInterface addon id, or the TukUI slug.
    pub(super) target: String,
    /// Short label for the confirmation line, e.g. `owner/repo`.
    pub(super) display: String,
    /// Chosen GitHub release asset filename/pattern (or `"source"`), when the user picked one
    /// from a multi-zip GitHub release.
    pub(super) github_asset: Option<String>,
}

impl DirectInstallRequest {
    /// The addon's name as far as the link tells: the repo for GitHub.
    pub(super) fn name(&self) -> String {
        match self.provider {
            DirectInstallProvider::Github => self
                .display
                .rsplit('/')
                .next()
                .unwrap_or(&self.display)
                .to_string(),
            DirectInstallProvider::Wowinterface | DirectInstallProvider::Tukui => {
                self.display.clone()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SearchInputIntent {
    Empty,
    /// GitHub, WoWInterface or TukUI: installs without a Wago API key.
    Direct(DirectInstallRequest),
    /// A Wago addon URL, carrying the parsed Wago slug.
    WagoUrl(String),
    /// Anything else: a Wago name search, exactly as before.
    WagoSearch(String),
    /// Looked like an addon URL but no provider accepted it.
    InvalidUrl(String),
}

impl SearchInputIntent {
    pub(super) fn needs_wago_key(&self) -> bool {
        matches!(self, Self::WagoUrl(_) | Self::WagoSearch(_))
    }
}

const UNSUPPORTED_URL_MESSAGE: &str =
    "LemonUp doesn't know that site. It can install from GitHub, WoWInterface, Wago.io and TukUI.";

/// Classifies overlay input in this order: GitHub repo URL, WoWInterface URL, TukUI target,
/// Wago URL; everything else is a Wago name search unless it looks like a URL.
pub(super) fn classify_search_input(input: &str) -> SearchInputIntent {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return SearchInputIntent::Empty;
    }

    let github = parse_github_target(trimmed);
    if let Ok(target) = &github {
        let display = target.trim_start_matches("https://github.com/").to_string();
        return SearchInputIntent::Direct(DirectInstallRequest {
            provider: DirectInstallProvider::Github,
            target: target.clone(),
            display,
            github_asset: None,
        });
    }

    let wowinterface = parse_wowinterface_target(trimmed);
    if let Ok(addon_id) = &wowinterface {
        return SearchInputIntent::Direct(DirectInstallRequest {
            provider: DirectInstallProvider::Wowinterface,
            target: addon_id.clone(),
            display: format!("addon {addon_id}"),
            github_asset: None,
        });
    }

    // Only a TukUI link installs at once. The bare name `elvui` or `tukui`
    // is a search, so addons named after it (ElvUI_WindTools) show too.
    let tukui = parse_tukui_target(trimmed);
    if let Ok(slug) = &tukui
        && looks_like_url(trimmed)
    {
        return SearchInputIntent::Direct(DirectInstallRequest {
            provider: DirectInstallProvider::Tukui,
            target: slug.clone(),
            display: tukui_display_name(slug),
            github_asset: None,
        });
    }

    let wago = parse_wago_target(trimmed);
    // A link, with or without `https://` in front; a bare word is a name to search for.
    let is_link = trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || matches!(
            crate::http::with_https(trimmed, "wago.io"),
            std::borrow::Cow::Owned(_)
        );
    if is_link && let Ok(slug) = &wago {
        return SearchInputIntent::WagoUrl(slug.clone());
    }

    if !looks_like_url(trimmed) {
        return SearchInputIntent::WagoSearch(trimmed.to_string());
    }

    let lowered = trimmed.to_ascii_lowercase();
    let host_error = if lowered.contains("github.com") {
        github.err()
    } else if lowered.contains("wowinterface.com") {
        wowinterface.err()
    } else if lowered.contains("tukui.org") {
        tukui.err()
    } else if lowered.contains("wago.io") {
        match wago {
            Err(error) => Some(error),
            Ok(_) => {
                Some("A Wago.io link looks like https://addons.wago.io/addons/<name>".to_string())
            }
        }
    } else {
        None
    };
    SearchInputIntent::InvalidUrl(host_error.unwrap_or_else(|| UNSUPPORTED_URL_MESSAGE.to_string()))
}

/// The request a pasted link to a known addon gives: its GitHub
/// repository, WoWInterface page or TukUI name. `None` for a CurseForge-only
/// entry, which has nothing to install, and for a Wago.io entry, which
/// installs as a Wago.io row.
pub(super) fn known_direct_request(addon: &KnownAddon) -> Option<DirectInstallRequest> {
    match &addon.source {
        KnownSource::GitHub { owner, repo, .. } => {
            match classify_search_input(&format!("https://github.com/{owner}/{repo}")) {
                SearchInputIntent::Direct(request) => Some(request),
                _ => None,
            }
        }
        KnownSource::WowInterface { id } => Some(DirectInstallRequest {
            provider: DirectInstallProvider::Wowinterface,
            target: id.to_string(),
            display: addon.name.clone(),
            github_asset: None,
        }),
        KnownSource::Tukui { slug } => {
            crate::tukui::parse_tukui_target(slug)
                .ok()
                .map(|target| DirectInstallRequest {
                    provider: DirectInstallProvider::Tukui,
                    target,
                    display: addon.name.clone(),
                    github_asset: None,
                })
        }
        KnownSource::Wago { .. } | KnownSource::CurseForgeOnly => None,
    }
}

/// The TukUI addon a search for exactly its name means: `elvui` or
/// `tukui`, in any case. A link is not a name.
pub(super) fn tukui_name_search(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if looks_like_url(trimmed) {
        return None;
    }
    parse_tukui_target(trimmed).ok()
}

fn tukui_display_name(slug: &str) -> String {
    match slug {
        "elvui" => "ElvUI",
        "tukui" => "Tukui",
        other => other,
    }
    .to_string()
}

fn looks_like_url(value: &str) -> bool {
    let lowered = value.to_ascii_lowercase();
    lowered.contains("://")
        || lowered.starts_with("www.")
        || ["github.com", "wowinterface.com", "tukui.org", "wago.io"]
            .iter()
            .any(|host| lowered.contains(host))
}

impl App {
    /// Whether an install from the Install sheet (Wago.io or direct) is running.
    pub(super) fn install_running(&self) -> bool {
        self.wago_install_in_progress
            || self.direct_install_in_progress
            || self.install_run.is_some()
    }

    /// Why an install can't start now: another install, or an update,
    /// delete or undo that is changing the AddOns folder.
    pub(super) fn install_busy_status(&self) -> Option<&'static str> {
        if self.wago_install_in_progress {
            Some("A Wago.io install is already running")
        } else if self.direct_install_in_progress || self.install_run.is_some() {
            Some("an addon install is already running")
        } else if self.dashboard.update_in_progress() {
            Some("Wait for the update to finish first.")
        } else if self.delete_in_progress {
            Some("Wait for the delete to finish first.")
        } else if self.undo_delete_in_progress {
            Some("Wait for the undo to finish first.")
        } else if self.toc_apply_running {
            Some("Wait for the .toc change to finish first.")
        } else if self.find.linking {
            Some("Wait for the find to finish first.")
        } else {
            None
        }
    }

    /// Why an update, delete or undo can't start now: an install, or a
    /// .toc change, is running.
    pub(super) fn install_running_status(&self) -> Option<&'static str> {
        if self.install_running() {
            Some("Wait for the install to finish first.")
        } else if self.toc_apply_running {
            Some("Wait for the .toc change to finish first.")
        } else if self.find.linking {
            Some("Wait for the find to finish first.")
        } else {
            None
        }
    }

    /// The addon `f` finds online: the current one, when it is not linked.
    pub(super) fn not_linked_current_item(&self) -> Option<&DashboardItem> {
        self.dashboard
            .selected_item()
            .filter(|item| item.source == SourceKind::Manual)
    }

    /// What enter does with the text in `pane`'s box: ask about a link,
    /// search Wago.io, or open the key box when a search needs a key and
    /// none is saved. An empty box after an install starts over.
    pub(super) fn search_submit_actions(
        &self,
        pane: SearchPaneState,
        api_key: Option<String>,
    ) -> Vec<AppAction> {
        let intent = classify_search_input(pane.query.value());
        if pane.in_progress {
            return vec![AppAction::SetSearchPaneState(pane)];
        }
        if let Some(busy) = self.install_busy_status() {
            return vec![
                AppAction::SetSearchPaneState(pane),
                AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Note,
                    DetailMode::Search,
                    busy,
                )),
            ];
        }
        match intent {
            SearchInputIntent::Empty => {
                vec![AppAction::SetSearchPaneState(pane.clear_install_state())]
            }
            // The line under the box already says why nothing happens.
            SearchInputIntent::InvalidUrl(_) => vec![AppAction::SetSearchPaneState(pane)],
            SearchInputIntent::Direct(request) => {
                self.request_direct_install_actions(pane, request)
            }
            // Known addons that match show without a key; the key box opens
            // when none does, or on enter again with the same name.
            SearchInputIntent::WagoSearch(query)
                if api_key.is_none()
                    && !pane.shows_known_rows_for(&query)
                    && !self.matching_known_rows(&query).is_empty() =>
            {
                let known = self.matching_known_rows(&query);
                let message = super::known_rows_need_key_message(known.len());
                vec![
                    AppAction::SetSearchPaneState(pane.show_known_rows(query, known)),
                    AppAction::SetStatus(self.dashboard_status_for(
                        StatusKind::Note,
                        DetailMode::Search,
                        &message,
                    )),
                ]
            }
            intent if intent.needs_wago_key() && api_key.is_none() => {
                vec![AppAction::SetSearchPaneState(pane.open_key_box())]
            }
            _ if self.dashboard.pending_delete_folders().is_some() => vec![
                AppAction::SetSearchPaneState(pane),
                AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Note,
                    DetailMode::Search,
                    "Answer the delete question first",
                )),
            ],
            SearchInputIntent::WagoUrl(target) => {
                let Some(addon_dir) = self.effective_addon_dir.clone() else {
                    return vec![
                        AppAction::SetSearchPaneState(pane),
                        AppAction::SetStatus(self.dashboard_status_for(
                            StatusKind::Problem,
                            DetailMode::Search,
                            "LemonUp doesn't know your AddOns folder yet",
                        )),
                    ];
                };
                let name = pane.query.value().trim().to_string();
                let request = PendingWagoInstallRequest {
                    target: target.clone(),
                    source: WagoInstallSource::DirectInput,
                };
                vec![
                    AppAction::SetSearchPaneState(pane.start_direct_install_check(&target, &name)),
                    AppAction::SetWagoInstallInProgress(true),
                    AppAction::StartWagoInstall {
                        addon_dir,
                        api_key: api_key.expect("checked above"),
                        request,
                        replace_folders: None,
                    },
                    AppAction::SetStatus(self.dashboard_status_for(
                        StatusKind::Working,
                        DetailMode::Search,
                        &format!("Installing {name} from Wago.io"),
                    )),
                ]
            }
            SearchInputIntent::WagoSearch(query) => vec![
                AppAction::SetSearchPaneState(pane.start_search()),
                AppAction::StartWagoSearch {
                    query: query.clone(),
                    api_key: api_key.expect("checked above"),
                },
                AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Working,
                    DetailMode::Search,
                    &format!("Searching Wago.io for \"{query}\""),
                )),
            ],
        }
    }

    /// Submit of a direct target: ask once, by the addon's name. Needs no Wago API key.
    pub(super) fn request_direct_install_actions(
        &self,
        pane: SearchPaneState,
        request: DirectInstallRequest,
    ) -> Vec<AppAction> {
        if let Some(blocked) = self.direct_install_blocked(&pane) {
            return blocked;
        }
        vec![AppAction::SetSearchPaneState(
            pane.request_direct_install(request),
        )]
    }

    /// Why the install question can't open now: the delete question is
    /// open, or the AddOns folder isn't known yet.
    fn direct_install_blocked(&self, pane: &SearchPaneState) -> Option<Vec<AppAction>> {
        if self.dashboard.pending_delete_folders().is_some() {
            return Some(vec![
                AppAction::SetSearchPaneState(pane.clone()),
                AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Note,
                    DetailMode::Search,
                    "Answer the delete question first",
                )),
            ]);
        }
        if self.effective_addon_dir.is_none() {
            return Some(vec![
                AppAction::SetSearchPaneState(pane.clone()),
                AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Problem,
                    DetailMode::Search,
                    "LemonUp doesn't know your AddOns folder yet",
                )),
            ]);
        }
        None
    }

    /// The game a name search is for: the AddOns folder's, Retail when it
    /// is not known yet.
    pub(super) fn search_flavor(&self) -> GameFlavor {
        self.effective_addon_dir
            .as_deref()
            .map_or(GameFlavor::Retail, GameFlavor::for_addons_dir)
    }

    /// The known addons for this game whose name has every word of `query`.
    /// A search for exactly `elvui` or `tukui` also gets that TukUI addon,
    /// first, so it installs as the name used to install it at once.
    pub(super) fn matching_known_rows(&self, query: &str) -> Vec<KnownAddon> {
        let mut rows: Vec<KnownAddon> =
            matching_known_addons(&self.known_addons, query, self.search_flavor())
                .into_iter()
                .cloned()
                .collect();
        if let Some(slug) = tukui_name_search(query) {
            let listed = self.known_addons.iter().find(|addon| {
                matches!(&addon.source, KnownSource::Tukui { slug: listed } if *listed == slug)
            });
            // A listed addon shows only for its games, as in Picks. Tukui
            // isn't listed; its install checks the game.
            let row = match listed {
                Some(addon) => addon
                    .games
                    .contains(&self.search_flavor())
                    .then(|| addon.clone()),
                None => Some(KnownAddon {
                    name: tukui_display_name(&slug),
                    source: KnownSource::Tukui { slug },
                    games: Vec::new(),
                    pick: None,
                }),
            };
            if let Some(row) = row {
                rows.insert(0, row);
            }
        }
        rows
    }

    /// Enter on a known addon's row: the question a pasted link to its
    /// repository asks, with the results kept behind it. A row LemonUp
    /// can't install does nothing, and so does any row while a search or an
    /// install runs.
    pub(super) fn install_known_actions(&self, addon: &KnownAddon) -> Vec<AppAction> {
        if !self.known_addon_installable(addon) || self.search_pane.busy() || self.install_running()
        {
            return vec![];
        }
        let Some(request) = known_direct_request(addon) else {
            return vec![];
        };
        if let Some(busy) = self.install_busy_status() {
            return vec![AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Note,
                DetailMode::Search,
                busy,
            ))];
        }
        let pane = self.search_pane.clone();
        if let Some(blocked) = self.direct_install_blocked(&pane) {
            return blocked;
        }
        vec![AppAction::SetSearchPaneState(
            pane.request_known_install(request),
        )]
    }

    /// Enter on "Install X from GitHub?" (`replace_folders` empty), or yes to
    /// replacing the folders the question listed. `name` is what the status says.
    pub(super) fn start_direct_install_actions(
        &self,
        request: DirectInstallRequest,
        replace_folders: Vec<String>,
        name: String,
    ) -> Vec<AppAction> {
        if let Some(busy) = self.install_busy_status() {
            return vec![AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Note,
                DetailMode::Search,
                busy,
            ))];
        }
        if self.dashboard.pending_delete_folders().is_some() {
            return vec![AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Note,
                DetailMode::Search,
                "Answer the delete question first",
            ))];
        }
        let Some(addon_dir) = self.effective_addon_dir.clone() else {
            return vec![AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Problem,
                DetailMode::Search,
                "LemonUp doesn't know your AddOns folder yet",
            ))];
        };
        let verb = if replace_folders.is_empty() {
            "Installing"
        } else {
            "Replacing your copy of"
        };
        vec![
            AppAction::SetSearchPaneState(self.search_pane.start_direct_install(request.clone())),
            AppAction::SetDirectInstallInProgress(true),
            AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Working,
                DetailMode::Search,
                &format!("{verb} {name} from {}", request.provider.label()),
            )),
            AppAction::StartDirectInstall {
                addon_dir,
                request,
                replace_folders,
            },
        ]
    }

    /// Enter in the Wago.io key box: saves the key the way Settings does,
    /// then runs the search that asked for it. The key is never shown.
    pub(super) fn save_wago_key_actions(&self) -> Vec<AppAction> {
        let Some(key) = self
            .search_pane
            .key_box
            .as_ref()
            .map(|key| key.value().trim().to_string())
            .filter(|key| !key.is_empty())
        else {
            return vec![];
        };
        let mut next = self.config_pane.clone();
        next.draft.wago_api_key = Some(key.clone());
        let saved = match self.config_store.write_config(&next.draft) {
            Ok(saved) => saved,
            Err(error) => {
                return vec![AppAction::SetStatus(self.dashboard_status_for(
                    StatusKind::Problem,
                    DetailMode::Search,
                    &format!("Couldn't save your Wago.io key: {error}"),
                ))];
            }
        };
        let mut actions = vec![
            AppAction::SetPersistedConfig(saved.clone()),
            AppAction::SetConfigPaneState(next.mark_saved(saved)),
            AppAction::SetStatus(self.dashboard_status_for(
                StatusKind::Done,
                DetailMode::Search,
                "Saved your Wago.io key",
            )),
        ];
        let pane = self.search_pane.close_key_box().clear_install_state();
        // The key lets the suggestions ask Wago.io for its list.
        let (pane, start) = self.with_suggestions_for_new_key(pane, key.clone());
        actions.extend(self.search_submit_actions(pane, Some(key)));
        actions.extend(start);
        actions
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DirectInstallOutcome {
    pub(super) addon_name: String,
    pub(super) parent_folder: String,
    pub(super) warning: Option<String>,
    pub(super) sync: AddonScanOutcome,
}

/// Installs through the provider functions the CLI install commands call (not a dry run);
/// those apply the flavor detection and WoW Forever rules for `addon_dir`. Folders already in
/// AddOns (a "Not linked" copy, say) on `replace_folders` are taken over like an update; any
/// other folder in the way comes back as `SourceErrorKind::FoldersInTheWay` (asked again), and
/// a folder of a linked addon as `SourceErrorKind::FoldersOfLinkedAddon` (never replaced).
pub(super) async fn run_direct_install_task(
    state_db_file: &Path,
    addon_dir: &Path,
    request: &DirectInstallRequest,
    replace_folders: &[String],
) -> std::result::Result<DirectInstallOutcome, SourceError> {
    // Said before the source is asked or anything is downloaded: the game may have been
    // patched while Install was open.
    lemonup_core::refuse_unknown_game_version(addon_dir)?;
    let mut database = StateDatabase::open(state_db_file).map_err(|error| error.to_string())?;
    let (addon_name, parent_folder, warning) = match request.provider {
        DirectInstallProvider::Github => {
            let summary = install_github_addon_checked(
                &mut database,
                addon_dir,
                &request.target,
                request.github_asset.as_deref(),
                false,
                replace_folders,
            )
            .await?;
            (summary.repo_name, summary.parent_folder, None)
        }
        DirectInstallProvider::Wowinterface => {
            let summary = install_wowinterface_addon_checked(
                &mut database,
                addon_dir,
                &request.target,
                false,
                replace_folders,
            )
            .await?;
            (summary.addon_name, summary.parent_folder, summary.warning)
        }
        DirectInstallProvider::Tukui => {
            let summary = install_tukui_addon_checked(
                &mut database,
                addon_dir,
                &request.target,
                false,
                replace_folders,
            )
            .await?;
            (summary.addon_name, summary.parent_folder, None)
        }
    };
    drop(database);
    let sync = sync_dashboard_state(state_db_file, addon_dir)?;
    // The installed addon's own name (its title) reads better than a repo slug.
    let addon_name = installed_addon_name(&sync, &parent_folder).unwrap_or(addon_name);
    Ok(DirectInstallOutcome {
        addon_name,
        parent_folder,
        warning,
        sync,
    })
}

/// The name the addon list shows for the addon installed at `parent_folder`.
pub(super) fn installed_addon_name(sync: &AddonScanOutcome, parent_folder: &str) -> Option<String> {
    sync.addons
        .iter()
        .find(|addon| addon.folder == parent_folder)
        .map(|addon| addon.name.trim().to_string())
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        DirectInstallProvider, DirectInstallRequest, SearchInputIntent, classify_search_input,
        tukui_name_search,
    };

    fn direct(provider: DirectInstallProvider, target: &str, display: &str) -> SearchInputIntent {
        SearchInputIntent::Direct(DirectInstallRequest {
            provider,
            target: target.to_string(),
            display: display.to_string(),
            github_asset: None,
        })
    }

    #[test]
    fn classifies_github_repo_url_as_direct_github_install() {
        assert_eq!(
            classify_search_input("  https://github.com/WeakAuras/WeakAuras2  "),
            direct(
                DirectInstallProvider::Github,
                "https://github.com/WeakAuras/WeakAuras2",
                "WeakAuras/WeakAuras2",
            )
        );
    }

    #[test]
    fn classifies_wowinterface_url_as_direct_install_by_addon_id() {
        assert_eq!(
            classify_search_input(
                "https://www.wowinterface.com/downloads/info25687-ElvUI_WindTools.html"
            ),
            direct(DirectInstallProvider::Wowinterface, "25687", "addon 25687")
        );
    }

    #[test]
    fn elvui_and_tukui_names_are_searches_and_their_links_install() {
        // The bare name searches, so addons named after it show too.
        for name in ["elvui", "ElvUI", " tukui "] {
            assert_eq!(
                classify_search_input(name),
                SearchInputIntent::WagoSearch(name.trim().to_string()),
                "{name}"
            );
        }
        assert_eq!(tukui_name_search(" ElvUI "), Some("elvui".to_string()));
        assert_eq!(tukui_name_search("tukui"), Some("tukui".to_string()));
        assert_eq!(tukui_name_search("elvui windtools"), None);
        assert_eq!(tukui_name_search("ElvUI_WindTools"), None);
        assert_eq!(tukui_name_search("tukui.org/elvui"), None);
        // A link to either still installs at once.
        assert_eq!(
            classify_search_input("https://tukui.org/elvui"),
            direct(DirectInstallProvider::Tukui, "elvui", "ElvUI")
        );
        assert_eq!(
            classify_search_input("tukui.org/tukui"),
            direct(DirectInstallProvider::Tukui, "tukui", "Tukui")
        );
    }

    #[test]
    fn classifies_wago_url_as_wago_install_with_slug() {
        assert_eq!(
            classify_search_input("https://addons.wago.io/addons/details"),
            SearchInputIntent::WagoUrl("details".to_string())
        );
    }

    #[test]
    fn classifies_plain_text_as_wago_search() {
        assert_eq!(
            classify_search_input("Details Damage Meter"),
            SearchInputIntent::WagoSearch("Details Damage Meter".to_string())
        );
        assert_eq!(
            classify_search_input("details"),
            SearchInputIntent::WagoSearch("details".to_string())
        );
        assert_eq!(classify_search_input("   "), SearchInputIntent::Empty);
    }

    #[test]
    fn classifies_unparsable_urls_as_invalid_with_provider_error() {
        match classify_search_input("https://github.com/WeakAuras") {
            SearchInputIntent::InvalidUrl(message) => {
                assert!(message.contains("github.com/<owner>/<repo>"), "{message}")
            }
            other => panic!("expected invalid url, got {other:?}"),
        }
        match classify_search_input("https://example.com/addon") {
            SearchInputIntent::InvalidUrl(message) => {
                assert!(
                    message.starts_with("LemonUp doesn't know that site"),
                    "{message}"
                )
            }
            other => panic!("expected invalid url, got {other:?}"),
        }
        // A link without `https://` to a page that isn't an addon is still a link, not a search.
        match classify_search_input("github.com/WeakAuras") {
            SearchInputIntent::InvalidUrl(message) => {
                assert!(message.contains("github.com/<owner>/<repo>"), "{message}")
            }
            other => panic!("expected invalid url, got {other:?}"),
        }
    }

    #[test]
    fn a_link_typed_without_https_installs_as_the_full_link_does() {
        for (short, full) in [
            (
                "github.com/WeakAuras/WeakAuras2",
                "https://github.com/WeakAuras/WeakAuras2",
            ),
            (
                "www.github.com/WeakAuras/WeakAuras2",
                "https://github.com/WeakAuras/WeakAuras2",
            ),
            (
                "GitHub.com/WeakAuras/WeakAuras2/",
                "https://github.com/WeakAuras/WeakAuras2",
            ),
            (
                "wowinterface.com/downloads/info4802-Pawn.html",
                "https://www.wowinterface.com/downloads/info4802-Pawn.html",
            ),
            (
                "www.wowinterface.com/downloads/info4802-Pawn.html",
                "https://www.wowinterface.com/downloads/info4802-Pawn.html",
            ),
            (
                "addons.wago.io/addons/details",
                "https://addons.wago.io/addons/details",
            ),
            (
                "wago.io/addons/details",
                "https://addons.wago.io/addons/details",
            ),
            ("tukui.org/elvui", "https://tukui.org/elvui"),
        ] {
            let typed = classify_search_input(short);
            assert!(
                matches!(
                    typed,
                    SearchInputIntent::Direct(_) | SearchInputIntent::WagoUrl(_)
                ),
                "{short}: {typed:?}"
            );
            assert_eq!(typed, classify_search_input(full), "{short}");
        }
    }

    #[test]
    fn a_github_link_is_always_asked_for_over_https() {
        for typed in [
            "github.com/WeakAuras/WeakAuras2",
            "http://github.com/WeakAuras/WeakAuras2",
            "https://github.com/WeakAuras/WeakAuras2",
        ] {
            assert_eq!(
                classify_search_input(typed),
                direct(
                    DirectInstallProvider::Github,
                    "https://github.com/WeakAuras/WeakAuras2",
                    "WeakAuras/WeakAuras2"
                ),
                "{typed}"
            );
        }
    }

    #[test]
    fn a_name_that_only_looks_like_a_site_is_not_read_as_its_link() {
        // Another site whose name ends like a known one, and a user name in front.
        for typed in [
            "notgithub.com/WeakAuras/WeakAuras2",
            "github.com@example.com/WeakAuras/WeakAuras2",
        ] {
            assert!(
                matches!(
                    classify_search_input(typed),
                    SearchInputIntent::InvalidUrl(_)
                ),
                "{typed}"
            );
        }
    }

    #[test]
    fn only_wago_intents_need_the_wago_key() {
        assert!(classify_search_input("details").needs_wago_key());
        assert!(classify_search_input("https://addons.wago.io/addons/details").needs_wago_key());
        assert!(!classify_search_input("https://tukui.org/elvui").needs_wago_key());
        assert!(!classify_search_input("https://github.com/owner/repo").needs_wago_key());
        assert!(!classify_search_input("https://example.com/addon").needs_wago_key());
    }
}
