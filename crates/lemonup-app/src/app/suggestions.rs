//! What Install suggests before anything is typed: the Picks for the game, Wago.io's popular
//! list and WoWInterface's most downloaded addons of the month, as rows that install, mark
//! and preview like search results.
//!
//! The Picks show at once. Wago.io (only with a key) and WoWInterface are asked together, and
//! both sections appear once both answered or failed. Wago.io's list is kept on disk for a
//! day; WoWInterface's file list is the one Find keeps, taken up to a day old.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use lemonup_core::GameFlavor;
use lemonup_core::discovery::same_name;
use lemonup_core::find::{TukuiPackage, WowiFile};
use lemonup_core::known_addons::picks;
use ratatui::buffer::Buffer;
use ratatui::widgets::Widget;

use super::render_install_search::search_table_widths;
use super::sheet::{SheetHit, SheetTarget, render_stateful};
use super::*;
use crate::source_error::SourceErrorKind;

/// Install's suggestions for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestions {
    pub(super) flavor: GameFlavor,
    /// The Picks for the game, in the list's order.
    pub(super) picks: Vec<KnownAddon>,
    pub(super) load: SuggestionsLoad,
    /// The row the cursor was on, kept while a search shows instead.
    pub(super) selected: Option<usize>,
    /// A fingerprint of the Wago.io key they were asked with (never the key),
    /// to tell when it changed.
    asked_key: Option<u64>,
    /// The id of the row the cursor was on, kept with `selected`.
    selected_id: Option<String>,
    /// Which asking these are, so only its own answer is taken.
    pub(super) request: u64,
}

/// A fingerprint of a Wago.io key, to tell one key from another without keeping it.
fn key_fingerprint(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// Each asking of the sources gets its own number.
static NEXT_SUGGESTIONS_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SuggestionsLoad {
    /// Wago.io and WoWInterface haven't both answered yet.
    Loading,
    Loaded(Box<SuggestionsAnswer>),
}

/// What the sources answered for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuggestionsAnswer {
    /// The asking this answers.
    pub(crate) request: u64,
    pub(crate) flavor: GameFlavor,
    pub(crate) wago: WagoPopular,
    pub(crate) wowi: Result<WowiSuggestions, SourceErrorKind>,
    /// The TukUI packages for the game, asked only when a Pick comes from TukUI.
    pub(crate) tukui: Result<Vec<TukuiPackage>, SourceErrorKind>,
}

/// Wago.io's popular list, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WagoPopular {
    /// No Wago.io key is saved, so Wago.io wasn't asked.
    NoKey,
    Failed(SourceErrorKind),
    Addons(Vec<WagoSearchResult>),
}

/// WoWInterface's most downloaded addons of the month for the game, and the files of the
/// WoWInterface Picks, for their versions and authors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WowiSuggestions {
    pub(crate) popular: Vec<WowiFile>,
    pub(crate) picks: Vec<WowiFile>,
}

/// The parts of the list, each over a range of the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    Picks,
    Wago,
    WowInterface,
}

impl Section {
    fn heading(self) -> &'static str {
        match self {
            Self::Picks => "LemonUp's Top Picks",
            Self::Wago => "Popular on Wago.io",
            Self::WowInterface => "Popular on WoWInterface",
        }
    }
}

/// The suggestions as result rows: the rows, the known addons behind the rows that are
/// one, and where each section's rows are.
pub(super) struct SuggestionRows {
    pub(super) results: Vec<WagoSearchResult>,
    pub(super) known: Vec<KnownAddon>,
    pub(super) sections: Vec<(Section, Range<usize>)>,
}

/// One line of the suggestions list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ListLine {
    Heading(&'static str),
    /// Why a section has no rows.
    Note(String),
    /// The result row at this index.
    Row(usize),
    Gap,
}

/// The line under a section that has no rows: why, in a few words.
pub(super) fn section_note(kind: SourceErrorKind, provider: &str) -> String {
    match kind {
        SourceErrorKind::NoConnection => format!("LemonUp couldn't reach {provider}."),
        SourceErrorKind::KeyRejected if provider == "Wago.io" => {
            "Wago.io didn't accept your Wago.io key.".to_string()
        }
        SourceErrorKind::SlowDown => format!("{provider} asked LemonUp to slow down."),
        _ => format!("{provider} didn't send its list."),
    }
}

const NO_KEY_NOTE: &str = "Add your Wago.io key in Settings to see this list.";

/// A Wago.io Pick as a Wago.io row, so it installs and marks like a search result. Its
/// popular-list row gives its version, author and downloads when Wago.io lists it.
fn wago_pick_row(
    addon: &KnownAddon,
    slug: &str,
    id: &str,
    popular: Option<&WagoSearchResult>,
) -> WagoSearchResult {
    let mut row = popular.cloned().unwrap_or_else(|| WagoSearchResult {
        id: id.to_string(),
        display_name: addon.name.clone(),
        summary: None,
        owner: None,
        authors: Vec::new(),
        website_url: Some(format!("https://addons.wago.io/addons/{slug}")),
        download_count: None,
        version: Some("Wago.io".to_string()),
    });
    row.display_name = addon.name.clone();
    row
}

/// A WoWInterface addon as a known row, with its version, author and downloads.
fn wowi_row(addon: &KnownAddon, file: Option<&WowiFile>) -> WagoSearchResult {
    let mut row = known_row(addon);
    if let Some(file) = file {
        row.owner = file.author.clone();
        row.download_count = file.downloads;
        row.version = Some(file.version.clone());
    }
    row
}

impl Suggestions {
    /// The Picks for `flavor` from `list`, waiting for the sources.
    pub(super) fn new(flavor: GameFlavor, list: &[KnownAddon]) -> Self {
        Self {
            flavor,
            picks: picks(list, flavor).into_iter().cloned().collect(),
            load: SuggestionsLoad::Loading,
            selected: None,
            asked_key: None,
            selected_id: None,
            request: NEXT_SUGGESTIONS_REQUEST.fetch_add(1, Ordering::Relaxed),
        }
    }

    fn answer(&self) -> Option<&SuggestionsAnswer> {
        match &self.load {
            SuggestionsLoad::Loaded(answer) => Some(answer),
            SuggestionsLoad::Loading => None,
        }
    }

    pub(super) fn loading(&self) -> bool {
        self.load == SuggestionsLoad::Loading
    }

    /// Whether opening Install asks the sources again: for another game, after a source
    /// failed, or once the key was saved, changed or removed.
    pub(super) fn needs_asking(&self, flavor: GameFlavor, key: Option<&str>) -> bool {
        // Another key than the one they were asked with: even while loading.
        if self.flavor != flavor || key.map(key_fingerprint) != self.asked_key {
            return true;
        }
        let has_key = key.is_some();
        match self.answer() {
            None => false,
            Some(answer) => {
                answer.wowi.is_err()
                    || answer.tukui.is_err()
                    || matches!(answer.wago, WagoPopular::Failed(_))
                    || (has_key && answer.wago == WagoPopular::NoKey)
            }
        }
    }

    /// The WoWInterface ids of the Picks, whose files give their versions.
    pub(super) fn wowi_pick_ids(&self) -> Vec<String> {
        self.picks
            .iter()
            .filter_map(|addon| match addon.source {
                KnownSource::WowInterface { id } => Some(id.to_string()),
                _ => None,
            })
            .collect()
    }

    /// Whether a Pick comes from TukUI, so TukUI is asked for its version.
    pub(super) fn has_tukui_pick(&self) -> bool {
        self.picks
            .iter()
            .any(|addon| matches!(addon.source, KnownSource::Tukui { .. }))
    }

    /// The pick line of the Wago.io Pick a row shows, if it is one.
    pub(super) fn wago_pick_line(&self, result: &WagoSearchResult) -> Option<&str> {
        self.picks.iter().find_map(|addon| match &addon.source {
            KnownSource::Wago { id, .. } if *id == result.id => addon.pick.as_deref(),
            _ => None,
        })
    }

    /// Every row: Picks, then Wago.io's list, then WoWInterface's. An addon shows once: a
    /// Pick wins over both lists, and Wago.io over WoWInterface.
    pub(super) fn rows(&self) -> SuggestionRows {
        let mut results = Vec::new();
        let mut known = Vec::new();
        let mut sections = Vec::new();
        let answer = self.answer();
        let wago_popular: &[WagoSearchResult] = match answer.map(|answer| &answer.wago) {
            Some(WagoPopular::Addons(addons)) => addons,
            _ => &[],
        };
        let wowi = answer.and_then(|answer| answer.wowi.as_ref().ok());

        // The names the Picks shown go by, so the lists don't show them again: a Wago.io
        // Pick's own name and Wago.io's name for it.
        let mut picked_names: Vec<String> = Vec::new();
        for addon in &self.picks {
            let shown = results.len();
            match &addon.source {
                KnownSource::Wago { slug, id } => {
                    let popular = wago_popular.iter().find(|result| result.id == *id);
                    if let Some(popular) = popular {
                        picked_names.push(popular.display_name.clone());
                    }
                    results.push(wago_pick_row(addon, slug, id, popular));
                }
                KnownSource::WowInterface { id } => {
                    let file = wowi
                        .and_then(|wowi| wowi.picks.iter().find(|file| file.id == id.to_string()));
                    if let Some(file) = file {
                        picked_names.push(file.title.clone());
                    }
                    results.push(wowi_row(addon, file));
                    known.push(addon.clone());
                }
                KnownSource::Tukui { slug } => {
                    // TukUI's version and author once it answered. A Pick TukUI
                    // doesn't list for this game is left out.
                    let mut row = known_row(addon);
                    if let Some(Ok(packages)) = answer.map(|answer| &answer.tukui) {
                        let Some(package) = packages
                            .iter()
                            .find(|package| package.id.eq_ignore_ascii_case(slug))
                        else {
                            continue;
                        };
                        row.owner = package.author.clone();
                        row.version = Some(package.version.clone());
                        picked_names.push(package.name.clone());
                    }
                    results.push(row);
                    known.push(addon.clone());
                }
                KnownSource::GitHub { .. } => {
                    results.push(known_row(addon));
                    known.push(addon.clone());
                }
                // A Pick always has something to install.
                KnownSource::CurseForgeOnly => {}
            }
            if results.len() > shown {
                picked_names.push(addon.name.clone());
            }
        }
        if !results.is_empty() {
            sections.push((Section::Picks, 0..results.len()));
        }
        let Some(answer) = answer else {
            return SuggestionRows {
                results,
                known,
                sections,
            };
        };

        let picked = |name: &str| picked_names.iter().any(|picked| same_name(picked, name));
        let start = results.len();
        let mut wago_rows: Vec<WagoSearchResult> = Vec::new();
        for result in wago_popular {
            // Once each: a Pick, or the same addon twice in Wago.io's list.
            if results.iter().any(|row| row.id == result.id)
                || wago_rows.iter().any(|row| row.id == result.id)
                || picked(&result.display_name)
            {
                continue;
            }
            wago_rows.push(result.clone());
        }
        results.extend(wago_rows.iter().cloned());
        sections.push((Section::Wago, start..results.len()));

        let start = results.len();
        if let Ok(wowi) = &answer.wowi {
            for file in &wowi.popular {
                let Ok(id) = file.id.parse::<u64>() else {
                    continue;
                };
                let addon = KnownAddon {
                    name: file.title.clone(),
                    source: KnownSource::WowInterface { id },
                    games: vec![self.flavor],
                    pick: None,
                };
                let row_id = known_row_id(&addon);
                if results.iter().any(|row| row.id == row_id)
                    || picked(&file.title)
                    || wago_rows
                        .iter()
                        .any(|result| same_name(&result.display_name, &file.title))
                {
                    continue;
                }
                results.push(wowi_row(&addon, Some(file)));
                known.push(addon);
            }
        }
        sections.push((Section::WowInterface, start..results.len()));
        SuggestionRows {
            results,
            known,
            sections,
        }
    }
}

impl SearchPaneState {
    /// The suggestions to show, if any: none when the setting is off.
    pub(super) fn with_suggestions(&self, suggestions: Option<Suggestions>) -> Self {
        let mut next = self.clone();
        next.suggestions = suggestions.map(Box::new);
        if next.suggestions.is_none() && next.showing_suggestions {
            next.leave_suggestions();
        } else if next.showing_suggestions {
            // The rows on screen are the new suggestions' rows.
            next.show_suggestions();
        }
        next
    }

    /// The sources answered. An answer for another game than the one shown is dropped.
    pub(super) fn suggestions_loaded(&self, answer: SuggestionsAnswer) -> Self {
        let mut next = self.clone();
        let Some(suggestions) = next.suggestions.as_mut() else {
            return next;
        };
        // An answer to an earlier asking (another game, another key, or
        // one that took longer) is dropped: the newer one is on its way.
        if suggestions.request != answer.request || suggestions.flavor != answer.flavor {
            return next;
        }
        suggestions.load = SuggestionsLoad::Loaded(Box::new(answer));
        if next.showing_suggestions && next.idle_and_empty() {
            next.show_suggestions();
        } else if next.showing_suggestions {
            // A question or the key box has the sheet: the rows under it stay
            // as they are, and the new ones show once it is idle again.
            next.remember_suggestions_row();
        }
        next
    }

    /// Whether the box is empty and nothing else has the sheet: no key box, search, run,
    /// question, result or failure.
    fn idle_and_empty(&self) -> bool {
        self.query.value().trim().is_empty()
            && self.key_box.is_none()
            && !self.in_progress
            && self.batch.is_none()
            && self.install_state == SearchInstallState::Idle
    }

    /// The suggestions take the rows when the box is empty and the sheet idle, and give
    /// them back once text is typed.
    pub(super) fn settle_suggestions(self) -> Self {
        let mut next = self;
        if next.showing_suggestions && !next.query.value().trim().is_empty() {
            next.leave_suggestions();
        } else if !next.showing_suggestions && next.suggestions.is_some() && next.idle_and_empty() {
            next.show_suggestions();
        }
        next
    }

    /// The suggestions become the rows. The cursor stays on the row it was on, by its id
    /// while they show, else where it was when they were left.
    fn show_suggestions(&mut self) {
        let Some(suggestions) = self.suggestions.as_deref() else {
            return;
        };
        let current = self
            .showing_suggestions
            .then(|| self.selected_result().map(|result| result.id.clone()))
            .flatten();
        let remembered_id = suggestions.selected_id.clone();
        let remembered = suggestions.selected;
        let previous = self
            .showing_suggestions
            .then_some(self.selected_result)
            .flatten();
        let rows = suggestions.rows();
        self.results = rows.results;
        self.known_rows = rows.known;
        self.last_query = None;
        self.known_only = false;
        self.showing_suggestions = true;
        let last = self.results.len().checked_sub(1);
        let position = |id: String| self.results.iter().position(|result| result.id == id);
        self.selected_result = current
            .and_then(position)
            // The row the cursor was on is gone: the one now in its place.
            .or(previous)
            // Back from a search or a question: the same addon, else its place.
            .or_else(|| remembered_id.and_then(position))
            .or(remembered)
            .and_then(|index| last.map(|last| index.min(last)));
        if self.selected_result.is_none() {
            self.focus = SearchFocus::Box;
        }
    }

    /// The suggestions to keep when the sheet opens again, with the row the
    /// cursor is on now, so they come back on it.
    pub(super) fn kept_suggestions(&self) -> Option<Box<Suggestions>> {
        let mut kept = self.suggestions.clone()?;
        if self.showing_suggestions && self.selected_result.is_some() {
            kept.selected = self.selected_result;
            kept.selected_id = self.selected_result().map(|result| result.id.clone());
        }
        Some(kept)
    }

    /// The suggestions stop showing; the row the cursor was on is kept for
    /// their return.
    pub(super) fn remember_suggestions_row(&mut self) {
        if !self.showing_suggestions {
            return;
        }
        let selected = self.selected_result;
        let selected_id = self.selected_result().map(|result| result.id.clone());
        if let Some(suggestions) = self.suggestions.as_mut() {
            suggestions.selected = selected;
            suggestions.selected_id = selected_id;
        }
        self.showing_suggestions = false;
    }

    /// Typing hides the suggestions; the row the cursor was on is kept for their return.
    fn leave_suggestions(&mut self) {
        self.remember_suggestions_row();
        self.results.clear();
        self.known_rows.clear();
        self.selected_result = None;
        self.focus = SearchFocus::Box;
    }

    /// The pick line of the Wago.io row, when it is one of the Picks.
    pub(super) fn wago_pick_line(&self, result: &WagoSearchResult) -> Option<&str> {
        if !self.showing_suggestions {
            return None;
        }
        self.suggestions.as_deref()?.wago_pick_line(result)
    }
}

impl App {
    /// `pane` with the suggestions for this game when the setting is on, and the request to
    /// ask the sources when they need asking. With the setting off there are none, and
    /// nothing is asked.
    pub(super) fn with_suggestions(
        &self,
        pane: SearchPaneState,
    ) -> (SearchPaneState, Option<AppAction>) {
        self.suggestions_for_key(pane, self.wago_api_key.clone(), false)
    }

    /// [`App::with_suggestions`] for a key just saved: asked again with it,
    /// even while an asking with another key is under way.
    pub(super) fn with_suggestions_for_new_key(
        &self,
        pane: SearchPaneState,
        api_key: String,
    ) -> (SearchPaneState, Option<AppAction>) {
        self.suggestions_for_key(pane, Some(api_key), true)
    }

    fn suggestions_for_key(
        &self,
        pane: SearchPaneState,
        api_key: Option<String>,
        new_key: bool,
    ) -> (SearchPaneState, Option<AppAction>) {
        if !self.config_pane.draft.show_addon_suggestions {
            return (pane.with_suggestions(None), None);
        }
        let flavor = self.search_flavor();
        if !new_key
            && let Some(current) = pane.suggestions.as_deref()
            && !current.needs_asking(flavor, api_key.as_deref())
        {
            return (pane, None);
        }
        let mut suggestions = Suggestions::new(flavor, &self.known_addons);
        suggestions.asked_key = api_key.as_deref().map(key_fingerprint);
        // The cursor stays on the row it is on now, or the one kept while a
        // search shows.
        if let Some(current) = pane.suggestions.as_deref()
            && current.flavor == flavor
        {
            if pane.showing_suggestions && pane.selected_result.is_some() {
                suggestions.selected = pane.selected_result;
                suggestions.selected_id = pane.selected_result().map(|result| result.id.clone());
            } else {
                suggestions.selected = current.selected;
                suggestions.selected_id = current.selected_id.clone();
            }
        }
        let action = AppAction::StartSuggestions { flavor, api_key };
        (pane.with_suggestions(Some(suggestions)), Some(action))
    }

    /// Asks Wago.io (with a key) and WoWInterface for `flavor`'s suggestions, together.
    pub(super) fn start_suggestions(&self, flavor: GameFlavor, api_key: Option<String>) {
        let Some(suggestions) = self.search_pane.suggestions.as_deref() else {
            return;
        };
        let pick_ids = suggestions.wowi_pick_ids();
        let ask_tukui = suggestions.has_tukui_pick();
        let request = suggestions.request;
        let sender = self.task_events_tx.clone();
        let cache_dir = self.suggestions_cache_dir();
        tokio::spawn(async move {
            let wago = async {
                match &api_key {
                    None => WagoPopular::NoKey,
                    Some(key) => {
                        match crate::wago::popular_wago_addons(key, flavor, &cache_dir).await {
                            Ok(addons) => WagoPopular::Addons(addons),
                            Err(error) => WagoPopular::Failed(error.kind),
                        }
                    }
                }
            };
            let wowi = async {
                crate::find::wowi_suggestions(&cache_dir, flavor, &pick_ids)
                    .await
                    .map_err(|error| error.kind)
            };
            let tukui = async {
                if !ask_tukui {
                    return Ok(Vec::new());
                }
                crate::tukui::tukui_suggestions(flavor)
                    .await
                    .map_err(|error| error.kind)
            };
            let (wago, wowi, tukui) = tokio::join!(wago, wowi, tukui);
            let _ = sender.send(AppTaskEvent::SuggestionsLoaded(Box::new(
                SuggestionsAnswer {
                    request,
                    flavor,
                    wago,
                    wowi,
                    tukui,
                },
            )));
        });
    }

    fn suggestions_cache_dir(&self) -> PathBuf {
        self.roots
            .paths(&self.runtime.profile_name)
            .map(|paths| paths.cache_dir)
            .unwrap_or_else(|_| self.data_dir.join("cache"))
    }

    /// Whether the suggestions' spinner turns: they show and the sources haven't answered.
    pub(super) fn suggestions_spinning(&self) -> bool {
        let pane = &self.search_pane;
        !self.ui_theme.reduce_motion
            && self.dashboard.detail_mode == DetailMode::Search
            && pane.showing_suggestions
            && pane.idle_and_empty()
            && pane
                .suggestions
                .as_deref()
                .is_some_and(Suggestions::loading)
    }

    /// The list's lines: each section's heading, then its rows or why it has none, with a
    /// gap between sections.
    fn suggestion_lines(&self) -> Vec<ListLine> {
        let pane = &self.search_pane;
        let Some(suggestions) = pane.suggestions.as_deref() else {
            return Vec::new();
        };
        let answer = suggestions.answer();
        let mut lines = Vec::new();
        for (section, rows) in suggestions.rows().sections {
            if !lines.is_empty() {
                lines.push(ListLine::Gap);
            }
            lines.push(ListLine::Heading(section.heading()));
            if !rows.is_empty() {
                lines.extend(rows.map(ListLine::Row));
                continue;
            }
            let note = match (section, answer) {
                (Section::Wago, Some(answer)) => match &answer.wago {
                    WagoPopular::NoKey => NO_KEY_NOTE.to_string(),
                    WagoPopular::Failed(kind) => section_note(*kind, "Wago.io"),
                    WagoPopular::Addons(_) => "Nothing more from Wago.io for this game.".into(),
                },
                (Section::WowInterface, Some(answer)) => match &answer.wowi {
                    Err(kind) => section_note(*kind, "WoWInterface"),
                    Ok(_) => "Nothing more from WoWInterface for this game.".into(),
                },
                _ => continue,
            };
            lines.push(ListLine::Note(note));
        }
        lines
    }

    /// The suggestions under the box: the column headings, the sections, and while the
    /// sources haven't answered, the spinner in the room under the Picks.
    pub(super) fn render_suggestions_list(&self, area: Rect, buffer: &mut Buffer) -> Vec<SheetHit> {
        // Where each suggestion is drawn, for the mouse.
        let mut hits = Vec::new();
        if area.height == 0 {
            return hits;
        }
        let pane = &self.search_pane;
        let loading = pane
            .suggestions
            .as_deref()
            .is_some_and(Suggestions::loading);
        let lines = self.suggestion_lines();
        // No downloads column (the Wago.io list isn't ordered by them, and
        // Picks mostly have none): the preview gives the count instead, and
        // the author keeps its column down to a narrower sheet than in search.
        let show_author = area.width >= 61;
        let version_width = self.search_results_version_width(area.width, show_author, false);
        Widget::render(
            Table::new(
                Vec::<Row>::new(),
                search_table_widths(show_author, false, version_width),
            )
            .header(self.search_header_row(show_author, false))
            .column_spacing(2),
            Rect::new(area.x, area.y, area.width, 1),
            buffer,
        );
        // A rule under the header, as under the search results' header.
        if area.height > 1 {
            buffer.set_string(
                area.x,
                area.y + 1,
                "─".repeat(usize::from(area.width.saturating_sub(2))),
                Style::default().fg(self.ui_theme.roles.border),
            );
        }
        let body = Rect::new(
            area.x,
            area.y + 2,
            area.width,
            area.height.saturating_sub(2),
        );
        if body.height == 0 {
            return hits;
        }
        // The spinner takes the room under the Picks while the sources are
        // asked: the whole list when the game has no Picks.
        let spinner_rows = if loading {
            let picks = u16::try_from(lines.len()).unwrap_or(u16::MAX);
            body.height
                .saturating_sub(picks.min(body.height.saturating_sub(1)))
        } else {
            0
        };
        let list_rows = usize::from(body.height.saturating_sub(spinner_rows));
        // Short of room, the gaps between sections go first.
        let lines = if lines.len() > list_rows {
            lines
                .into_iter()
                .filter(|line| *line != ListLine::Gap)
                .collect()
        } else {
            lines
        };
        let focused = pane.results_focused();
        let selected_line = pane
            .selected_result
            .filter(|_| focused)
            .and_then(|index| lines.iter().position(|line| *line == ListLine::Row(index)));
        let (start, end) = window(&lines, selected_line, list_rows);
        // Only headings and notes out of sight: no count of rows.
        let more = |count: usize, arrow: &str, place: &str| {
            let text = if count == 0 {
                format!("{arrow} more {place}")
            } else {
                format!("{arrow} {count} more {place}")
            };
            Line::from(Span::styled(text, self.ui_theme.roles.muted))
        };
        let rows_in = |range: &[ListLine]| {
            range
                .iter()
                .filter(|line| matches!(line, ListLine::Row(_)))
                .count()
        };
        let mut y = body.y;
        for (index, line) in lines[start..end].iter().enumerate() {
            let row_area = Rect::new(body.x, y, body.width, 1);
            y += 1;
            // The first and last lines say how many rows are out of sight.
            if index == 0 && start > 0 {
                Paragraph::new(more(rows_in(&lines[..=start]), "↑", "above"))
                    .render(row_area, buffer);
                continue;
            }
            if index + 1 == end - start && end < lines.len() {
                Paragraph::new(more(rows_in(&lines[end - 1..]), "↓", "below"))
                    .render(row_area, buffer);
                continue;
            }
            match line {
                ListLine::Heading(text) => Paragraph::new(Line::from(Span::styled(
                    format!(" {text}"),
                    Style::default()
                        .fg(self.ui_theme.roles.text)
                        .add_modifier(Modifier::BOLD),
                )))
                .render(row_area, buffer),
                ListLine::Note(text) => Paragraph::new(Line::from(Span::styled(
                    format!("   {text}"),
                    self.ui_theme.roles.muted,
                )))
                .render(row_area, buffer),
                ListLine::Row(index) => {
                    let Some(result) = pane.results.get(*index) else {
                        continue;
                    };
                    hits.push(SheetHit::new(row_area, SheetTarget::Row(*index)));
                    let selected = focused && pane.selected_result == Some(*index);
                    let row =
                        self.search_result_row(result, selected, show_author, false, version_width);
                    let mut state = TableState::default();
                    render_stateful(
                        Table::new(
                            vec![row],
                            search_table_widths(show_author, false, version_width),
                        )
                        .column_spacing(2),
                        row_area,
                        buffer,
                        &mut state,
                    );
                    self.place_result_picture(result, row_area, buffer);
                }
                ListLine::Gap => {}
            }
        }
        let room = Rect::new(
            body.x,
            y,
            body.width,
            body.height.saturating_sub(y - body.y),
        );
        if spinner_rows > 0 && room.height > 0 {
            let mut spans = vec![Span::styled(
                format!("{} ", self.spinner_frame()),
                Style::default().fg(self.ui_theme.roles.lemon),
            )];
            spans.extend(super::working_text_spans(
                "Loading popular addons…",
                self.ui_theme.roles.text,
                self.ui_theme.roles.lemon,
                self.ui_theme.reduce_motion,
            ));
            let line_y = room.y + room.height.saturating_sub(1) / 2;
            Paragraph::new(Line::from(spans))
                .alignment(Alignment::Center)
                .render(Rect::new(room.x, line_y, room.width, 1), buffer);
        }
        hits
    }
}

/// The lines `[start, end)` that fit in `rows`. When some are out of sight,
/// the first line shown (when lines are above) and the last (when lines are
/// below) say how many, so `selected` is kept clear of both.
fn window(lines: &[ListLine], selected: Option<usize>, rows: usize) -> (usize, usize) {
    let count = lines.len();
    if count <= rows {
        return (0, count);
    }
    if rows == 0 {
        return (0, 0);
    }
    // On the last row, the notes under it come into sight too, as far as
    // the row stays clear of the "more above" line.
    if let Some(line) = selected.filter(|line| *line >= 1 && *line < count)
        && rows >= 3
        && !lines[line + 1..]
            .iter()
            .any(|later| matches!(later, ListLine::Row(_)))
    {
        let start = (count - rows).min(line - 1);
        let end = start + rows;
        // Only worth it when a heading or note comes into sight, under the
        // row and above the "more below" line.
        let shown_below = if end < count { end - 1 } else { end };
        if lines[line + 1..shown_below]
            .iter()
            .any(|later| matches!(later, ListLine::Heading(_) | ListLine::Note(_)))
        {
            return (start, end);
        }
    }
    let selected = selected.unwrap_or(0).min(count - 1);
    // From the top while the selected line sits above the "more below" line.
    if selected + 1 < rows {
        return (0, rows);
    }
    // Else the selected line sits just above the "more below" line, or last.
    let end = (selected + 2).min(count);
    (end - rows, end)
}

#[cfg(test)]
mod tests {
    use super::{ListLine, window};

    #[test]
    fn the_window_keeps_the_selected_line_clear_of_the_more_lines() {
        let lines: Vec<ListLine> = (0..10).map(ListLine::Row).collect();
        // Everything fits.
        assert_eq!(window(&lines, Some(9), 10), (0, 10));
        // From the top while the line sits above "more below".
        assert_eq!(window(&lines, None, 4), (0, 4));
        assert_eq!(window(&lines, Some(2), 4), (0, 4));
        // Then just above "more below", or last.
        assert_eq!(window(&lines, Some(3), 4), (1, 5));
        assert_eq!(window(&lines, Some(9), 4), (6, 10));
        // No room: nothing.
        assert_eq!(window(&lines, Some(3), 0), (0, 0));
    }

    #[test]
    fn a_window_of_one_or_two_lines_on_the_last_row_holds() {
        let lines = vec![
            ListLine::Heading("Picks"),
            ListLine::Row(0),
            ListLine::Row(1),
            ListLine::Heading("Wago"),
            ListLine::Note("why".into()),
        ];
        // Too small to keep clear of the "more" lines, but no panic.
        for rows in 1..=2 {
            let (start, end) = window(&lines, Some(2), rows);
            assert_eq!(end - start, rows);
            assert!(end <= lines.len());
        }
    }

    #[test]
    fn on_the_last_row_the_window_reaches_the_notes_under_it() {
        let lines = vec![
            ListLine::Heading("Picks"),
            ListLine::Row(0),
            ListLine::Row(1),
            ListLine::Gap,
            ListLine::Heading("Wago"),
            ListLine::Note("why".into()),
        ];
        // The last row stays clear of the "more above" line.
        assert_eq!(window(&lines, Some(2), 5), (1, 6));
        assert_eq!(window(&lines, Some(2), 3), (1, 4));
        // Not on the last row: as before.
        assert_eq!(window(&lines, Some(1), 3), (0, 3));
    }
}
