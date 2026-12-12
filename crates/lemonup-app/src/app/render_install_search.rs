use ratatui::buffer::Buffer;
use ratatui::widgets::Widget;

use super::direct_install::DirectInstallProvider;
use super::install_marks::{RunRow, RunState};
use super::sheet::{
    SheetBody, SheetHit, SheetRoom, SheetTarget, render_stateful, text_height, wrap_lines,
    wrap_lines_hanging,
};
use super::*;

/// The preview has the addon's picture only in a sheet at least this tall, so the list keeps
/// its rows at 80x24.
const PREVIEW_PICTURE_MIN_HEIGHT: u16 = 26;
use crate::github::GithubTokenSource;
use crate::source_error::FolderClash;

/// The Addon column never gets narrower than this to make room for the
/// version.
const SEARCH_ADDON_MIN_WIDTH: u16 = 16;
/// Names come first: the Version column grows past its minimum only once
/// the Addon column is this wide.
const SEARCH_ADDON_ROOMY_WIDTH: u16 = 29;
/// The Version column grows from the first to the second to fit the longest
/// version shown.
const SEARCH_VERSION_MIN_WIDTH: u16 = 12;
const SEARCH_VERSION_MAX_WIDTH: u16 = 18;

/// The width of the Version column for versions up to `longest` characters,
/// in a table `table_width` wide. The Addon column gets its roomy width
/// first; when there is no room the column stays at its minimum and
/// versions are cut.
fn search_version_width(
    longest: usize,
    table_width: u16,
    show_author: bool,
    show_downloads: bool,
) -> u16 {
    let columns: u16 = 2 + u16::from(show_author) + u16::from(show_downloads);
    let others =
        if show_downloads { 9 } else { 0 } + if show_author { 20 } else { 0 } + 2 * (columns - 1);
    let room = table_width.saturating_sub(others + SEARCH_ADDON_ROOMY_WIDTH);
    let wanted = u16::try_from(longest)
        .unwrap_or(u16::MAX)
        .clamp(SEARCH_VERSION_MIN_WIDTH, SEARCH_VERSION_MAX_WIDTH);
    wanted.min(room.max(SEARCH_VERSION_MIN_WIDTH))
}

/// The results' column widths. The suggestions leave out downloads.
pub(super) fn search_table_widths(
    show_author: bool,
    show_downloads: bool,
    version_width: u16,
) -> Vec<Constraint> {
    let mut widths = vec![Constraint::Min(SEARCH_ADDON_MIN_WIDTH)];
    if show_author {
        widths.push(Constraint::Length(20));
    }
    if show_downloads {
        widths.push(Constraint::Length(9));
    }
    widths.push(Constraint::Length(version_width));
    widths
}

/// Columns the selected addons' rail takes, with its gap and border.
const SELECTED_RAIL_WIDTH: u16 = 28;
/// The narrowest sheet that shows the rail; narrower ones show a line.
const SELECTED_RAIL_MIN_SHEET_WIDTH: u16 = 90;

/// After the name of a selected addon you already have: it installs again
/// over your copy.
const REINSTALL_LABEL: &str = "(reinstall)";

/// The preview line for a result you have a copy of that isn't linked:
/// what enter does, or what selecting it does (`selecting`).
fn not_linked_copy_line(selecting: Option<&str>) -> String {
    match selecting {
        None => "You have a copy that isn't linked. Enter replaces it with this one.".to_string(),
        Some(when) => format!("You have a copy that isn't linked. {when}, this one replaces it."),
    }
}

/// How many terminal cells `text` takes.
fn cells(text: &str) -> usize {
    Span::raw(text).width()
}

/// The longest start of `characters` that fits in `width` cells.
fn fit_cells(characters: impl Iterator<Item = char>, width: usize) -> String {
    let mut used = 0;
    let mut fitted = String::new();
    for character in characters {
        used += text_input::char_width(character);
        if used > width {
            break;
        }
        fitted.push(character);
    }
    fitted
}

/// `text` cut to `width` cells, ending in `ellipsis` when it was cut.
fn cut_with_ellipsis(text: &str, width: usize, ellipsis: &str) -> String {
    if cells(text) <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(cells(ellipsis));
    format!("{}{ellipsis}", fit_cells(text.chars(), keep))
}

/// How many characters a marquee over `text` scrolls by until its end
/// fits in `width` cells.
fn marquee_steps(text: &str, width: usize) -> usize {
    let mut used = 0;
    let mut start = text.chars().count();
    for character in text.chars().rev() {
        used += text_input::char_width(character);
        if used > width {
            break;
        }
        start -= 1;
    }
    start
}

/// What the sheet says for each kind of source error: what happened and
/// what to do. The raw error is shown under it as a technical detail.
/// `github_token` is where the GitHub token in use comes from, if one is sent.
pub(crate) fn source_error_advice(
    kind: SourceErrorKind,
    provider: &str,
    github_token: Option<GithubTokenSource>,
) -> String {
    let github = provider == "GitHub";
    match kind {
        SourceErrorKind::NoConnection => format!(
            "LemonUp couldn't reach {provider}. Check your internet connection and try again."
        ),
        SourceErrorKind::KeyRejected if provider == "Wago.io" => {
            "Wago.io didn't accept your Wago.io key. Check it and paste it again.".to_string()
        }
        SourceErrorKind::KeyRejected if github => match github_token {
            Some(GithubTokenSource::Settings) => "GitHub didn't accept your GitHub token. Check \
                                                  it in Settings, then try again."
                .to_string(),
            // A new value in the variable counts only once LemonUp starts again.
            Some(GithubTokenSource::Environment(name)) => {
                format!("GitHub didn't accept the token in {name}. Replace or unset it.")
            }
            None => "GitHub turned down LemonUp's request. Try again later.".to_string(),
        },
        SourceErrorKind::KeyRejected => {
            format!("{provider} turned down LemonUp's request. Try again later.")
        }
        SourceErrorKind::NotFound => {
            format!("{provider} doesn't have that addon. Check the name or the link and try again.")
        }
        SourceErrorKind::SlowDown if github && github_token.is_none() => {
            "GitHub's limit of 60 requests an hour is used up. Add a GitHub token in Settings to \
             raise it, or try again later."
                .to_string()
        }
        SourceErrorKind::SlowDown => {
            format!("{provider} asked LemonUp to slow down. Wait a few minutes, then try again.")
        }
        SourceErrorKind::FoldersInTheWay => {
            "Its folders are already in your AddOns folder.".to_string()
        }
        SourceErrorKind::FoldersOfLinkedAddon => "Its folders belong to an addon LemonUp \
                                                  already keeps updated, so LemonUp won't \
                                                  replace them."
            .to_string(),
        SourceErrorKind::WrongRepository => "The repository may have a new owner. LemonUp won't \
                                             install it until its list is updated."
            .to_string(),
        SourceErrorKind::MultipleReleaseAssets => "This GitHub release has several zip files. \
                                                   Open its link directly to choose one."
            .to_string(),
        SourceErrorKind::Other => "Something went wrong on the way. Try again; if it keeps \
                                   happening, the technical detail helps with a bug report."
            .to_string(),
    }
}

/// What `provider` asking LemonUp to slow down means while its pause still holds at `now`:
/// `GitHub is rate limited until 14:32 (23 min).`, with how to raise GitHub's limit when no
/// token was sent. `None` for any other failure, or once the time has passed.
pub(crate) fn rate_limited_advice(
    kind: SourceErrorKind,
    provider: &str,
    retry_at: Option<OffsetDateTime>,
    github_token: Option<GithubTokenSource>,
    now: OffsetDateTime,
) -> Option<String> {
    let until = retry_at.filter(|until| kind == SourceErrorKind::SlowDown && *until > now)?;
    let mut advice = format!(
        "{provider} is rate limited {}.",
        crate::source_pause::until_text(until, now)
    );
    if provider == "GitHub" && github_token.is_none() {
        advice.push_str(" Add a GitHub token in Settings to raise the limit.");
    }
    Some(advice)
}

/// `source_error_advice`, naming the folder and the linked addon it belongs
/// to when an install was refused for that.
pub(crate) fn install_error_advice(
    kind: SourceErrorKind,
    provider: &str,
    clash: Option<&FolderClash>,
    github_token: Option<GithubTokenSource>,
) -> String {
    let linked = clash.map_or(&[][..], |clash| clash.linked.as_slice());
    // An addon a newer LemonUp linked shows as "Not linked" here, so this version does not
    // claim to keep it updated.
    let newer = clash.is_some_and(|clash| clash.newer_version_linked);
    let keeps = if newer {
        "a newer LemonUp linked"
    } else {
        "LemonUp already keeps updated"
    };
    match (kind, linked) {
        (SourceErrorKind::FoldersOfLinkedAddon, [(folder, addon)]) => {
            format!("{folder} belongs to {addon}, which {keeps}, so LemonUp won't replace it.")
        }
        (SourceErrorKind::FoldersOfLinkedAddon, [(folder, addon), rest @ ..]) => {
            let others = if rest.iter().all(|(_, owner)| owner == addon) {
                format!("{addon}, which {keeps}")
            } else if newer {
                format!("{addon} and other linked addons")
            } else {
                format!("{addon} and other addons LemonUp already keeps updated")
            };
            format!(
                "{folder} and {} more belong to {others}, so LemonUp won't replace them.",
                rest.len()
            )
        }
        _ => source_error_advice(kind, provider, github_token),
    }
}

/// "matches" for one addon, "match" for any other count.
fn match_verb(count: usize) -> &'static str {
    if count == 1 { "matches" } else { "match" }
}

/// Whether `url` is the GitHub link of `owner/repo`, read the way updates read
/// it, so a link kept from 1.x (`www.`, `.git`) still counts.
fn github_url_names_repo(url: &str, owner: &str, repo: &str) -> bool {
    crate::github::github_url_is_repo(url, owner, repo)
}

/// Columns before the text of "  Technical detail: ".
const TECHNICAL_DETAIL_INDENT: u16 = 20;

/// An addon already in the list that a result matches.
pub(super) struct InstalledCopy {
    pub(super) linked: bool,
}

impl App {
    /// The box (always drawn), one line saying what enter will do with its
    /// text, then the body for what the sheet is doing. The results get the
    /// rows the rest leaves.
    ///
    /// The sheet is as tall as it can be under the header in every state,
    /// the room the results get, so typing, searching, results and messages
    /// never move or resize it. Results past that scroll.
    pub(super) fn search_sheet_body(&self, room: &SheetRoom) -> SheetBody<'_> {
        let (width, max_height) = (room.width, room.clear_of_header());
        let mut body = SheetBody::new();
        body.reserve(max_height);
        // The selected addons stay in sight: a column on the right when the
        // sheet is wide enough, else one line pinned to its bottom.
        let mut width = width;
        let mut selected_rows = 0u16;
        if let Some(rail) = self.search_selected_rail(width, max_height) {
            body.rail(SELECTED_RAIL_WIDTH, rail);
            width = width.saturating_sub(SELECTED_RAIL_WIDTH).max(1);
        } else if let Some(line) = self.search_selected_line(width) {
            selected_rows = 1;
            body.footer(vec![line]).footer_at_bottom();
        }
        body.widget(3, |area, buffer| self.render_search_input(area, buffer))
            .target_last(SheetTarget::SearchBox)
            .text(vec![self.search_hint_line()])
            .gap(1);

        let pane = &self.search_pane;
        if pane.key_box.is_some() {
            body.text(self.search_key_box_intro_lines())
                .widget(3, |area, buffer| self.render_wago_key_box(area, buffer))
                .text(vec![self.body_keys_line(&[
                    (
                        "enter",
                        if pane.query.value().trim().is_empty() {
                            "save the key"
                        } else {
                            "save the key and search"
                        },
                        true,
                    ),
                    ("esc", "back to the search box", false),
                ])]);
            return body;
        }
        if let Some(request) = pane.pending_direct_install() {
            // As tall as its lines once wrapped inside the border, so a long
            // name never pushes the keys out of the card.
            let card_width = width.min(68);
            let card = wrap_lines(
                &self.direct_install_card_lines(request),
                card_width.saturating_sub(2).max(1),
            );
            let height = u16::try_from(card.len()).unwrap_or(u16::MAX) + 2;
            body.widget(height, move |area, buffer| {
                let card_area = Rect::new(area.x, area.y, card_width.min(area.width), area.height);
                Paragraph::new(card)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(self.ui_theme.roles.border)),
                    )
                    .render(card_area, buffer);
            });
            return body;
        }
        if let Some((request, release_tag, assets, selected)) = pane.pending_github_asset_choice() {
            let roles = self.ui_theme.roles;
            let cursor_bar = if self.ui_theme.symbols.simple {
                "> "
            } else {
                "▌ "
            };
            body.text(vec![
                Line::from(Span::styled(
                    format!("Choose a file from {} ({release_tag})", request.name()),
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "This GitHub release has several zip files. Pick one to install.",
                    roles.muted,
                )),
            ])
            .gap(1);
            for (index, asset) in assets.iter().enumerate() {
                let is_selected = index == selected;
                let mut name_style =
                    Style::default().fg(if is_selected { roles.lemon } else { roles.text });
                if is_selected {
                    name_style = name_style.add_modifier(Modifier::BOLD);
                }
                let mut spans = vec![
                    Span::styled(
                        if is_selected { cursor_bar } else { "  " },
                        Style::default().fg(roles.lemon),
                    ),
                    Span::styled(asset.name.clone(), name_style),
                ];
                if let Some(size) = asset.size {
                    spans.push(Span::styled(
                        format!(
                            "  {}",
                            lemonup_core::github_release::format_asset_size(size)
                        ),
                        roles.muted,
                    ));
                }
                body.text(vec![Line::from(spans)])
                    .list_row(index, is_selected);
            }
            let source_index = assets.len();
            let source_selected = selected == source_index;
            let mut source_style = Style::default().fg(if source_selected {
                roles.amber
            } else {
                roles.text
            });
            if source_selected {
                source_style = source_style.add_modifier(Modifier::BOLD);
            }
            let source_lines = vec![
                Line::from(vec![
                    Span::styled(
                        if source_selected { cursor_bar } else { "  " },
                        Style::default().fg(roles.amber),
                    ),
                    Span::styled("Source code (default branch)", source_style),
                ]),
                Line::from(Span::styled(
                    "  May not be what you want: source archives can lack packaged files or the folder layout WoW expects.",
                    if source_selected {
                        Style::default().fg(roles.amber)
                    } else {
                        roles.muted
                    },
                )),
            ];
            body.text(source_lines)
                .list_row(source_index, source_selected);
            return body;
        }
        // While the selected ones install, a row for each. A question about
        // one of them shows over the list.
        if pane.batch.is_some() {
            body.text(self.batch_run_lines(width, max_height.saturating_sub(5)));
            return body;
        }
        if let Some(lines) = self.search_state_lines(width) {
            body.text(lines);
            return body;
        }
        if pane.showing_suggestions {
            let preview = self.search_selected_preview_lines(width);
            // Box, hint, gap, the preview and the selected line. The list
            // takes the rest, so the sheet doesn't move as the lists load.
            let fixed = 5u16
                .saturating_add(self.preview_height(&preview, width, max_height))
                .saturating_add(selected_rows);
            let height = max_height.saturating_sub(fixed).max(5);
            body.list_widget(height, |area, buffer| {
                self.render_suggestions_list(area, buffer)
            })
            .focus_last();
            self.push_preview(&mut body, preview, width, max_height);
            return body;
        }
        if pane.results.is_empty() {
            body.text(self.search_empty_state_lines());
            return body;
        }

        let preview = self.search_selected_preview_lines(width);
        // Box, hint, gap, the preview and the selected line.
        let fixed = 5u16
            .saturating_add(self.preview_height(&preview, width, max_height))
            .saturating_add(selected_rows);
        // The header, the rule under it, and a row for each.
        let needed = u16::try_from(pane.results.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        let room = max_height.saturating_sub(fixed);
        let results_height = if needed <= room {
            needed
        } else {
            room.max(needed.min(5))
        };
        body.list_widget(results_height, |area, buffer| {
            self.render_search_results_list(area, buffer)
        })
        .focus_last();
        self.push_preview(&mut body, preview, width, max_height);
        body
    }

    /// Whether the preview has the selected addon's picture beside its text: pictures are on,
    /// the preview names an addon, and the sheet is tall enough to keep room for the list.
    fn preview_has_picture(&self, preview: &[Line<'static>], max_height: u16) -> bool {
        self.pictures_on() && preview.len() > 2 && max_height >= PREVIEW_PICTURE_MIN_HEIGHT
    }

    /// The rows the preview takes, with the picture on the left of its text.
    fn preview_height(&self, preview: &[Line<'static>], width: u16, max_height: u16) -> u16 {
        if !self.preview_has_picture(preview, max_height) {
            return text_height(preview, width);
        }
        let (picture_width, picture_height) = pictures::PREVIEW_PICTURE;
        let text = text_height(&preview[2..], width.saturating_sub(picture_width + 2));
        2 + text.max(picture_height)
    }

    /// Adds the preview: the rule, then the selected addon's picture on the left of its text.
    fn push_preview<'a>(
        &'a self,
        body: &mut SheetBody<'a>,
        mut preview: Vec<Line<'static>>,
        width: u16,
        max_height: u16,
    ) {
        if preview.is_empty() {
            return;
        }
        if !self.preview_has_picture(&preview, max_height) {
            body.text(preview);
            return;
        }
        let height = self.preview_height(&preview, width, max_height) - 2;
        let text = preview.split_off(2);
        body.text(preview);
        body.widget(height, move |area, canvas| {
            let (picture_width, picture_height) = pictures::PREVIEW_PICTURE;
            if let Some(result) = self.search_pane.selected_result() {
                self.pictures.place_in_sheet(
                    &self.result_picture(result),
                    &result.display_name,
                    Rect::new(
                        area.x,
                        area.y,
                        picture_width.min(area.width),
                        picture_height.min(area.height),
                    ),
                    canvas,
                    &self.ui_theme.roles,
                    pictures::PictureSize::Large,
                );
            }
            let text_area = Rect::new(
                area.x + picture_width + 2,
                area.y,
                area.width.saturating_sub(picture_width + 2),
                area.height,
            );
            Paragraph::new(wrap_lines(&text, text_area.width)).render(text_area, canvas);
        });
    }

    /// Where a result's picture comes from: a known addon's own source, else Wago.io.
    pub(super) fn result_picture(&self, result: &WagoSearchResult) -> pictures::PictureId {
        use pictures::PictureId;
        match self
            .search_pane
            .known_entry(result)
            .map(|addon| &addon.source)
        {
            Some(KnownSource::GitHub { owner, .. }) => PictureId::GitHub(owner.clone()),
            Some(KnownSource::Wago { id, .. }) => PictureId::Wago(id.clone()),
            Some(KnownSource::WowInterface { id }) => PictureId::WowInterface(id.to_string()),
            Some(KnownSource::Tukui { slug }) => PictureId::Tukui(slug.clone()),
            Some(KnownSource::CurseForgeOnly) => PictureId::None,
            None => PictureId::Wago(result.id.clone()),
        }
    }

    /// The small picture of the result on the row drawn at `row` (on the sheet's canvas),
    /// after its cursor bar and mark.
    pub(super) fn place_result_picture(
        &self,
        result: &WagoSearchResult,
        row: Rect,
        canvas: &mut Buffer,
    ) {
        if !self.pictures_on() || row.width < 6 {
            return;
        }
        self.pictures.place_in_sheet(
            &self.result_picture(result),
            &result.display_name,
            Rect::new(row.x + 3, row.y, 2, 1),
            canvas,
            &self.ui_theme.roles,
            pictures::PictureSize::Row,
        );
    }

    /// The addons selected to install, on one line pinned to the bottom of
    /// the sheet, so they stay in sight through new searches. Names that
    /// don't fit become "+N more". None while nothing is selected, and
    /// while a run installs them or shows how it went.
    pub(super) fn search_selected_line(&self, width: u16) -> Option<Line<'static>> {
        let pane = &self.search_pane;
        if !self.selected_addons_show() {
            return None;
        }
        // Addons you already have say they reinstall.
        let labels: Vec<&str> = pane
            .marks
            .items()
            .iter()
            .map(|addon| {
                if self.marked_reinstall(addon) {
                    REINSTALL_LABEL
                } else {
                    ""
                }
            })
            .collect();
        let names: Vec<String> = pane
            .marks
            .items()
            .iter()
            .zip(&labels)
            .map(|(addon, label)| {
                if label.is_empty() {
                    addon.name().to_string()
                } else {
                    format!("{} {label}", addon.name())
                }
            })
            .collect();
        let label = format!("Selected ({}): ", names.len());
        let room = usize::from(width).saturating_sub(cells(&label) + 2);
        let more = |left: usize| {
            if left == 0 {
                String::new()
            } else {
                format!(" +{left} more")
            }
        };
        let all = names.join(", ");
        let mut shown = String::new();
        if cells(&all) <= room {
            shown = all;
        } else {
            for (index, name) in names.iter().enumerate() {
                let next = if shown.is_empty() {
                    name.clone()
                } else {
                    format!("{shown}, {name}")
                };
                if cells(&next) + cells(&more(names.len() - index - 1)) > room {
                    if shown.is_empty() {
                        // Even the first name is too long: cut it short,
                        // keeping its reinstall label.
                        let tail = more(names.len() - 1);
                        let label = if labels[0].is_empty() {
                            String::new()
                        } else {
                            format!(" {}", labels[0])
                        };
                        shown = cut_with_ellipsis(
                            pane.marks.items()[0].name(),
                            room.saturating_sub(cells(&tail) + cells(&label)),
                            self.ui_theme.symbols.ellipsis,
                        );
                        shown.push_str(&label);
                        shown.push_str(&tail);
                    } else {
                        shown.push_str(&more(names.len() - index));
                    }
                    break;
                }
                shown = next;
            }
        }
        let lemon = Style::default().fg(self.ui_theme.roles.lemon);
        Some(Line::from(vec![
            Span::styled("● ", lemon),
            Span::styled(label, lemon.add_modifier(Modifier::BOLD)),
            Span::styled(shown, Style::default().fg(self.ui_theme.roles.text)),
        ]))
    }

    /// The addons selected to install, in a column on the right of the
    /// sheet, one per row, so they stay in sight through new searches. The
    /// column is there from the moment Install opens, so selecting the first
    /// addon or starting a run never moves the rest of the sheet: with
    /// nothing selected it says how to select, and while a run installs them
    /// each one shows how it is going. None when the sheet is too narrow for
    /// it (the line takes over).
    fn search_selected_rail(&self, width: u16, height: u16) -> Option<Vec<Line<'static>>> {
        if width < SELECTED_RAIL_MIN_SHEET_WIDTH {
            return None;
        }
        let pane = &self.search_pane;
        let roles = self.ui_theme.roles;
        let lemon = Style::default().fg(roles.lemon);
        // The rail's gap, border and space before the text.
        let room = usize::from(SELECTED_RAIL_WIDTH.saturating_sub(3));
        let ellipsis = self.ui_theme.symbols.ellipsis;
        let count = match &pane.batch {
            Some(batch) => batch.total(),
            None => pane.marks.items().len(),
        };
        let mut lines = vec![
            Line::from(Span::styled(
                format!("Selected ({count})"),
                lemon.add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
        ];
        // Each entry: its mark, its name, and a muted note after the name.
        let mut entries: Vec<(Span<'static>, String, Style, Option<String>)> = Vec::new();
        if let Some(batch) = &pane.batch {
            // How the run is going, counted by state with the marks of its
            // rows, so the column stays short and repeats no names the rows
            // beside it show.
            let symbols = self.ui_theme.symbols;
            let count = |matches: fn(&RunState) -> bool| {
                batch
                    .rows()
                    .iter()
                    .filter(|row| matches(&row.state))
                    .count()
            };
            let states: [(usize, &str, Style, &str); 7] = [
                (
                    count(|state| matches!(state, RunState::Installing)),
                    self.spinner_frame(),
                    lemon,
                    "installing",
                ),
                (
                    count(|state| matches!(state, RunState::Held(_))),
                    "?",
                    lemon,
                    "need your answer",
                ),
                (
                    count(|state| matches!(state, RunState::Waiting)),
                    "○",
                    roles.muted,
                    "waiting",
                ),
                (
                    count(|state| matches!(state, RunState::Installed(_))),
                    symbols.done,
                    Style::default().fg(roles.green),
                    "installed",
                ),
                (
                    count(|state| matches!(state, RunState::Failed(_))),
                    symbols.failed,
                    Style::default().fg(roles.red),
                    "didn't install",
                ),
                (
                    count(|state| matches!(state, RunState::Kept)),
                    "·",
                    roles.muted,
                    "kept your copy",
                ),
                (
                    count(|state| matches!(state, RunState::NotTried)),
                    "·",
                    roles.muted,
                    "not tried",
                ),
            ];
            // The marks share a column, as wide as the widest one.
            let mark_width = states
                .iter()
                .map(|(_, mark, _, _)| cells(mark))
                .max()
                .unwrap_or(1);
            let text = Style::default().fg(roles.text);
            for (count, mark, style, word) in states {
                if count == 0 || lines.len() >= usize::from(height) {
                    continue;
                }
                let pad = " ".repeat(mark_width.saturating_sub(cells(mark)) + 1);
                lines.push(Line::from(vec![
                    Span::styled(format!("{mark}{pad}"), style),
                    Span::styled(format!("{count} {word}"), text),
                ]));
            }
            return Some(lines);
        } else {
            let items = pane.marks.items();
            if items.is_empty() {
                // Only while the sheet shows rows to select: not over the
                // key box, a link to install, or an install under way, where
                // space does something else or nothing.
                let rows_shown = pane.key_box.is_none()
                    && pane.pending_direct_install().is_none()
                    && pane.pending_github_asset_choice().is_none()
                    && !self.install_running()
                    && (pane.showing_suggestions || !pane.results.is_empty())
                    && self
                        .search_state_lines(width.saturating_sub(SELECTED_RAIL_WIDTH).max(1))
                        .is_none();
                // The key stands out as a pill, lit as the key line lights a
                // key. It goes after the words when it fits there whole, else
                // on a row of its own.
                let room = u16::try_from(room).unwrap_or(u16::MAX);
                let mut hint = wrap_lines(
                    &[Line::from(Span::styled(
                        "Select multiple with",
                        roles.muted,
                    ))],
                    room,
                );
                let pill = Span::styled(
                    " space ",
                    Style::default()
                        .fg(roles.background)
                        .bg(roles.lemon)
                        .add_modifier(Modifier::BOLD),
                );
                match hint.last_mut() {
                    Some(last) if last.width() + 1 + pill.width() <= usize::from(room) => {
                        last.spans.push(Span::raw(" "));
                        last.spans.push(pill);
                    }
                    _ => hint.push(Line::from(pill)),
                }
                // Whole or not at all.
                if rows_shown && lines.len() + hint.len() <= usize::from(height) {
                    lines.extend(hint);
                }
                return Some(lines);
            }
            // The entry for the row the cursor is on lights up, so space's
            // effect on the rail is plain.
            let cursor_id = pane
                .results_focused()
                .then(|| pane.selected_result())
                .flatten()
                .map(|result| result.id.as_str());
            for addon in items {
                let style = if cursor_id == Some(addon.id()) {
                    lemon.add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                // Addons you already have say they reinstall, after the name.
                let label = self
                    .marked_reinstall(addon)
                    .then(|| format!(" {REINSTALL_LABEL}"));
                entries.push((
                    Span::styled("● ", lemon),
                    addon.name().to_string(),
                    style,
                    label,
                ));
            }
        }
        // Past the sheet's height, the last row counts the rest.
        let rows = usize::from(height).saturating_sub(lines.len()).max(1);
        let shown = if entries.len() > rows {
            rows - 1
        } else {
            entries.len()
        };
        let hidden = entries.len() - shown;
        for (mark, name, style, label) in entries.into_iter().take(shown) {
            let name = cut_with_ellipsis(
                &name,
                room.saturating_sub(cells(&mark.content) + label.as_deref().map_or(0, cells)),
                ellipsis,
            );
            let mut spans = vec![mark, Span::styled(name, style)];
            if let Some(label) = label {
                spans.push(Span::styled(label, roles.muted));
            }
            lines.push(Line::from(spans));
        }
        if hidden > 0 {
            lines.push(Line::from(Span::styled(
                format!("  +{hidden} more"),
                roles.muted,
            )));
        }
        Some(lines)
    }

    /// Whether the selected addons show beside the search: something is
    /// selected, and no run is installing them or showing how it went.
    fn selected_addons_show(&self) -> bool {
        let pane = &self.search_pane;
        !pane.marks.is_empty()
            && pane.batch.is_none()
            && !matches!(pane.install_state, SearchInstallState::BatchDone(_))
    }

    /// Whether typed keys go to the install box right now.
    fn search_box_focused(&self) -> bool {
        let pane = &self.search_pane;
        pane.key_box.is_none()
            && pane.pending_direct_install().is_none()
            && pane.pending_github_asset_choice().is_none()
            && pane.pending_direct_replace().is_none()
            && !pane.results_focused()
            && !self.install_running()
            && pane.batch.is_none()
    }

    pub(super) fn render_search_input(&self, area: Rect, buffer: &mut Buffer) {
        let focused = self.search_box_focused();
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(if focused {
                Style::default().fg(self.ui_theme.roles.lemon)
            } else {
                Style::default().fg(self.ui_theme.roles.border)
            })
            .title(" Addon name or link ");
        let room = usize::from(area.width.saturating_sub(2));
        // Dimmed while an install or a run is on: the box takes no text then.
        let text_style = if self.install_running() || self.search_pane.batch.is_some() {
            self.ui_theme.roles.muted
        } else {
            Style::default()
                .fg(self.ui_theme.roles.lemon)
                .add_modifier(Modifier::BOLD)
        };
        let spans = self.search_pane.query.spans(
            room,
            text_style,
            Style::default().fg(self.ui_theme.roles.lemon),
            focused,
        );
        Paragraph::new(Line::from(spans))
            .block(block)
            .render(area, buffer);
    }

    fn render_wago_key_box(&self, area: Rect, buffer: &mut Buffer) {
        let width = area.width.min(82);
        let area = Rect::new(area.x, area.y, width, area.height);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.ui_theme.roles.lemon))
            .title(" Wago.io key ");
        let key = self.search_pane.key_box.clone().unwrap_or_default();
        let room = usize::from(area.width.saturating_sub(2));
        let mut spans = key.masked('•').spans(
            room,
            Style::default().fg(self.ui_theme.roles.lemon),
            Style::default().fg(self.ui_theme.roles.lemon),
            true,
        );
        if key.is_empty() {
            spans.push(Span::styled(
                " paste your key here",
                self.ui_theme.roles.muted,
            ));
        }
        Paragraph::new(Line::from(spans))
            .block(block)
            .render(area, buffer);
    }

    /// The line under the box: what enter will do with the text.
    pub(super) fn search_hint_line(&self) -> Line<'static> {
        let pane = &self.search_pane;
        let muted = self.ui_theme.roles.muted;
        let quiet = matches!(
            pane.install_state,
            SearchInstallState::Success { .. }
                | SearchInstallState::BatchDone(_)
                | SearchInstallState::Error { .. }
                | SearchInstallState::Checking { .. }
                | SearchInstallState::Installing { .. }
                | SearchInstallState::InstallingDirect { .. }
                | SearchInstallState::ChooseGithubAsset { .. }
        ) || pane.in_progress;
        // During a run, also while a question waits between two installs.
        if (self.install_running() || pane.batch.is_some()) && pane.key_box.is_none() {
            return Line::from(Span::styled(
                "Installing. You can type again when it's done.",
                muted,
            ));
        }
        if quiet && pane.key_box.is_none() {
            return Line::from("");
        }
        match classify_search_input(pane.query.value()) {
            SearchInputIntent::Empty if pane.showing_suggestions && pane.key_box.is_none() => {
                Line::from(Span::styled(
                    "Type a name or paste a GitHub, WoWInterface or Wago.io link.",
                    muted,
                ))
            }
            SearchInputIntent::Empty => Line::from(""),
            SearchInputIntent::Direct(request) => Line::from(Span::styled(
                match request.provider {
                    DirectInstallProvider::Tukui => {
                        format!("Installs {} from TukUI.", request.display)
                    }
                    provider => format!("That's a {} link.", provider.label()),
                },
                muted,
            )),
            SearchInputIntent::WagoUrl(_) => {
                Line::from(Span::styled("That's a Wago.io link.", muted))
            }
            SearchInputIntent::WagoSearch(query) => {
                let count = pane.results.len();
                let shown = count > 0 && pane.last_query.as_deref() == Some(query.as_str());
                if shown && let Some(note) = &pane.wago_failed {
                    return Line::from(Span::styled(
                        note.clone(),
                        Style::default().fg(self.ui_theme.roles.amber),
                    ));
                }
                let text = if shown && pane.known_only {
                    known_rows_need_key_message(count)
                } else if shown && !pane.some_result_has_every_word() {
                    NO_ADDON_HAS_EVERY_WORD.to_string()
                } else if shown && pane.has_known_rows() {
                    // Known addons are not on Wago.io.
                    format!(
                        "{count} addon{} {} \"{query}\"",
                        plural_suffix(count),
                        match_verb(count)
                    )
                } else if shown {
                    format!(
                        "{count} addon{} on Wago.io {} \"{query}\"",
                        plural_suffix(count),
                        match_verb(count)
                    )
                } else {
                    format!("Search Wago.io for \"{query}\"")
                };
                Line::from(Span::styled(text, muted))
            }
            SearchInputIntent::InvalidUrl(message) => Line::from(Span::styled(
                message,
                Style::default().fg(self.ui_theme.roles.amber),
            )),
        }
    }

    fn search_key_box_intro_lines(&self) -> Vec<Line<'static>> {
        let rejected = matches!(
            self.search_pane.install_state,
            SearchInstallState::Error {
                kind: SourceErrorKind::KeyRejected,
                ..
            }
        );
        let headline = if rejected {
            "Wago.io didn't accept that key. Check it and paste it again."
        } else if self.search_pane.query.value().trim().is_empty() {
            // Enter on a suggested Wago.io addon, with nothing to search.
            "Installing from Wago.io needs your Wago.io key."
        } else {
            "Searching Wago.io needs your Wago.io key."
        };
        vec![
            Line::from(Span::styled(
                headline,
                Style::default()
                    .fg(self.ui_theme.roles.text)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                Span::raw("Wago gives a key to its Patreon supporters: "),
                Span::styled(
                    "addons.wago.io/patreon",
                    Style::default().fg(self.ui_theme.roles.blue),
                ),
            ]),
            Line::from(Span::styled(
                "GitHub, WoWInterface and TukUI links work without one.",
                self.ui_theme.roles.muted,
            )),
            Line::from(""),
        ]
    }

    /// Keys written into the body, as the mockups show them.
    fn body_keys_line(&self, keys: &[(&str, &str, bool)]) -> Line<'static> {
        let mut spans = Vec::new();
        for (index, (key, label, primary)) in keys.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("          "));
            }
            spans.push(Span::styled(
                key.to_string(),
                Style::default()
                    .fg(if *primary {
                        self.ui_theme.roles.lemon
                    } else {
                        self.ui_theme.roles.blue
                    })
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                label.to_string(),
                if *primary {
                    Style::default().fg(self.ui_theme.roles.text)
                } else {
                    self.ui_theme.roles.muted
                },
            ));
        }
        Line::from(spans)
    }

    fn direct_install_card_lines(&self, request: &DirectInstallRequest) -> Vec<Line<'static>> {
        let link = match request.provider {
            DirectInstallProvider::Github => format!("github.com/{}", request.display),
            // A pasted link names the addon by its id; a Pick by its name.
            DirectInstallProvider::Wowinterface
                if request.display == format!("addon {}", request.target) =>
            {
                format!("wowinterface.com, {}", request.display)
            }
            DirectInstallProvider::Wowinterface => {
                format!("wowinterface.com/downloads/info{}", request.target)
            }
            DirectInstallProvider::Tukui => "tukui.org".to_string(),
        };
        vec![
            Line::from(Span::styled(
                format!(
                    " Install {} from {}?",
                    request.name(),
                    request.provider.label()
                ),
                Style::default()
                    .fg(self.ui_theme.roles.text)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(format!(" {link}"), self.ui_theme.roles.muted)),
            Line::from(""),
            {
                let mut line =
                    self.body_keys_line(&[("enter", "install", true), ("esc", "not now", false)]);
                line.spans.insert(0, Span::raw("     "));
                line
            },
        ]
    }

    /// The body while something runs, is done, failed or waits for the
    /// replace question, `width` columns wide. `None` when the sheet shows
    /// results or examples.
    pub(super) fn search_state_lines(&self, width: u16) -> Option<Vec<Line<'static>>> {
        let pane = &self.search_pane;
        let title = Style::default()
            .fg(self.ui_theme.roles.text)
            .add_modifier(Modifier::BOLD);
        let working = |text: String| {
            let mut spans = vec![Span::styled(
                format!("{} ", self.spinner_frame()),
                Style::default().fg(self.ui_theme.roles.lemon),
            )];
            spans.extend(working_text_spans(
                &text,
                self.ui_theme.roles.text,
                self.ui_theme.roles.lemon,
                self.ui_theme.reduce_motion,
            ));
            vec![Line::from(spans)]
        };
        // A run of selected addons shows its own rows (`batch_run_lines`).
        let installing =
            |name: &str, from: &str| working(format!("Installing {name} from {from}…"));
        match &pane.install_state {
            SearchInstallState::Checking { addon_name, .. }
            | SearchInstallState::Installing { addon_name, .. } => {
                return Some(installing(addon_name, "Wago.io"));
            }
            SearchInstallState::InstallingDirect { request } => {
                return Some(installing(&request.name(), request.provider.label()));
            }
            SearchInstallState::BatchDone(summary) => {
                return Some(self.batch_summary_lines(summary, width));
            }
            SearchInstallState::ConfirmDirectReplace { name, .. } => {
                return Some(vec![Line::from(Span::styled(
                    format!("{name}'s folders are already in your AddOns folder."),
                    self.ui_theme.roles.muted,
                ))]);
            }
            SearchInstallState::Success {
                addon_name,
                parent_folder,
                warning,
                ..
            } => {
                let mut lines = vec![
                    Line::from(Span::styled(
                        format!("{} {addon_name} is installed.", self.ui_theme.symbols.done),
                        Style::default()
                            .fg(self.ui_theme.roles.green)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(vec![
                        Span::raw("  It's in your addon list now. Reload the game interface ("),
                        Span::styled("/reload", title),
                        Span::raw(") to use it."),
                    ]),
                ];
                if let Some(warning) = warning {
                    lines.push(Line::from(Span::styled(
                        format!("  {warning}"),
                        Style::default().fg(self.ui_theme.roles.amber),
                    )));
                }
                // The sheet has no status line: what marking it Ignored in
                // CurseForge did shows here.
                if let Some((kind, note)) = self.curseforge_details_note(parent_folder) {
                    let color = super::curseforge_mark::note_color(kind, self.ui_theme.roles);
                    lines.push(Line::from(Span::styled(
                        format!("  {note}"),
                        Style::default().fg(color),
                    )));
                }
                lines.push(Line::from(""));
                let enter = self.finished_enter_label();
                let mut keys = self.body_keys_line(&[
                    ("enter", enter.as_str(), true),
                    ("esc", "back to my addons", false),
                ]);
                keys.spans.insert(0, Span::raw("  "));
                lines.push(keys);
                return Some(lines);
            }
            SearchInstallState::Error {
                addon_name,
                provider,
                kind,
                detail,
                clash,
                github_token,
                retry_at,
                ..
            } => {
                let headline = match addon_name {
                    Some(name) => format!("! Couldn't install {name}."),
                    None => format!("! Couldn't search {provider}."),
                };
                let mut keys = if pane.retry_refused() {
                    self.body_keys_line(&[("esc", "close", false)])
                } else {
                    self.body_keys_line(&[("enter", "try again", true), ("esc", "close", false)])
                };
                keys.spans.insert(0, Span::raw("  "));
                let mut lines = vec![
                    Line::from(Span::styled(
                        headline,
                        Style::default()
                            .fg(self.ui_theme.roles.red)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(format!(
                        "  {}",
                        rate_limited_advice(
                            *kind,
                            provider,
                            *retry_at,
                            *github_token,
                            OffsetDateTime::now_utc()
                        )
                        .unwrap_or_else(|| install_error_advice(
                            *kind,
                            provider,
                            clash.as_ref(),
                            *github_token
                        ))
                    )),
                    Line::from(""),
                    keys,
                    Line::from(""),
                ];
                // A long detail wraps under its own start, not under the label.
                lines.extend(wrap_lines_hanging(
                    &[Line::from(Span::styled(
                        format!("  Technical detail: {detail}"),
                        self.ui_theme.roles.muted,
                    ))],
                    width,
                    TECHNICAL_DETAIL_INDENT,
                ));
                return Some(lines);
            }
            SearchInstallState::Idle
            | SearchInstallState::ConfirmReplace { .. }
            | SearchInstallState::ConfirmDirect { .. }
            | SearchInstallState::ChooseGithubAsset { .. } => {}
        }
        if pane.in_progress {
            let query = pane.last_query.clone().unwrap_or_default();
            return Some(working(format!("Searching Wago.io for \"{query}\"…")));
        }
        None
    }

    /// One row per addon of a run: a mark for where it is, its name, its
    /// source, and a word on how it went. A failure's advice wraps under
    /// the word.
    fn batch_rows_lines(&self, rows: &[RunRow], width: u16) -> Vec<Line<'static>> {
        let (groups, shared) = self.batch_row_groups(rows, width, None);
        groups.into_iter().flatten().chain(shared).collect()
    }

    /// `batch_rows_lines`, as the wrapped lines of each row, then the advice
    /// said once under them. The row with id `asking` is the one the open
    /// question is about.
    fn batch_row_groups(
        &self,
        rows: &[RunRow],
        width: u16,
        asking: Option<&str>,
    ) -> (Vec<Vec<Line<'static>>>, Vec<Line<'static>>) {
        // Advice that several failed the same way for is said once, under
        // the list; their rows just say they didn't install.
        let shared = |advice: &str| {
            rows.iter()
                .filter(|row| matches!(&row.state, RunState::Failed(other) if other == advice))
                .count()
                > 1
        };
        let roles = self.ui_theme.roles;
        let symbols = self.ui_theme.symbols;
        let muted = roles.muted;
        let glyph_width = if symbols.simple { 4 } else { 2 };
        let marked: Vec<_> = rows
            .iter()
            .map(|row| match &row.state {
                // Downloaded, nothing changed: its question comes once the
                // downloads are done.
                RunState::Held(_) => (
                    "?",
                    Style::default().fg(roles.lemon),
                    "Needs your answer".to_string(),
                    if asking == Some(row.id.as_str()) {
                        Style::default().fg(roles.lemon)
                    } else {
                        muted
                    },
                ),
                // An addon you already have says it reinstalls, from the start.
                RunState::Waiting if row.reinstall => ("○", muted, "Reinstall".to_string(), muted),
                RunState::Waiting => ("○", muted, String::new(), muted),
                RunState::Installing => (
                    self.spinner_frame(),
                    Style::default().fg(roles.lemon),
                    format!(
                        "{}{}",
                        if row.reinstall {
                            "Reinstalling"
                        } else {
                            "Installing"
                        },
                        symbols.ellipsis
                    ),
                    Style::default().fg(roles.lemon),
                ),
                RunState::Installed(warning) => (
                    symbols.done,
                    Style::default().fg(roles.green),
                    warning.clone().unwrap_or_else(|| {
                        if row.reinstall {
                            "Reinstalled"
                        } else {
                            "Installed"
                        }
                        .to_string()
                    }),
                    if warning.is_some() {
                        Style::default().fg(roles.amber)
                    } else {
                        muted
                    },
                ),
                RunState::Kept => ("·", muted, "Kept your copy".to_string(), muted),
                RunState::Failed(advice) => (
                    symbols.failed,
                    Style::default().fg(roles.red),
                    if shared(advice) {
                        "Didn't install".to_string()
                    } else {
                        advice.clone()
                    },
                    Style::default().fg(roles.text),
                ),
                RunState::NotTried => ("·", muted, "Not tried".to_string(), muted),
            })
            .collect();
        let longest = rows.iter().map(|row| cells(&row.name)).max().unwrap_or(0);
        // The sources share a column as wide as the longest one in the run.
        let source_width = rows
            .iter()
            .map(|row| cells(row.source))
            .max()
            .unwrap_or(0)
            .max(cells("Wago.io"));
        // The indent, the mark, and the source with its gaps.
        let chrome = 2 + glyph_width + 2 + source_width + 2;
        let width_cells = usize::from(width);
        // Names get the room the longest word leaves on one line, counting
        // at least "Needs your answer" so the column stays put as rows move
        // between their short words. When a word would wrap anyway, it
        // starts before the middle, so it keeps at least half the width and
        // wraps under itself.
        let longest_word = marked
            .iter()
            .map(|(_, _, word, _)| cells(word))
            .max()
            .unwrap_or(0)
            .max(cells("Needs your answer"));
        let fits = longest.min(width_cells.saturating_sub(chrome + longest_word));
        let half = longest
            .min((width_cells / 2).saturating_sub(1 + chrome))
            .max(8);
        let name_width = fits.max(half);
        let word_at = chrome + name_width;
        let mut groups = Vec::new();
        for (row, (glyph, glyph_style, word, word_style)) in rows.iter().zip(marked) {
            let name_style =
                if matches!(row.state, RunState::Installing) || asking == Some(row.id.as_str()) {
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD)
                } else if matches!(row.state, RunState::Waiting | RunState::NotTried) {
                    muted
                } else {
                    Style::default().fg(roles.text)
                };
            let name = cut_with_ellipsis(&row.name, name_width, symbols.ellipsis);
            let line = Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    format!(
                        "{glyph}{}",
                        " ".repeat(glyph_width.saturating_sub(cells(glyph)))
                    ),
                    glyph_style,
                ),
                Span::styled(
                    format!(
                        "{name}{}",
                        " ".repeat(name_width.saturating_sub(cells(&name)) + 2)
                    ),
                    name_style,
                ),
                Span::styled(
                    format!(
                        "{}{}",
                        row.source,
                        " ".repeat(source_width.saturating_sub(cells(row.source)) + 2)
                    ),
                    muted,
                ),
                Span::styled(word, word_style),
            ]);
            groups.push(wrap_lines_hanging(
                &[line],
                width,
                u16::try_from(word_at).unwrap_or(u16::MAX),
            ));
        }
        let mut said: Vec<&str> = Vec::new();
        for row in rows {
            if let RunState::Failed(advice) = &row.state
                && shared(advice)
                && !said.contains(&advice.as_str())
            {
                said.push(advice);
            }
        }
        let mut lines = Vec::new();
        if !said.is_empty() {
            lines.push(Line::from(""));
            let advice: Vec<Line<'static>> = said
                .iter()
                .map(|advice| Line::from(format!("  {advice}")))
                .collect();
            lines.extend(wrap_lines_hanging(&advice, width, 2));
        }
        (groups, lines)
    }

    /// While the selected addons install: how far the run is, then a row
    /// for each, kept to `height` rows around the one asked about, else the
    /// first one still installing.
    pub(super) fn batch_run_lines(&self, width: u16, height: u16) -> Vec<Line<'static>> {
        let Some(batch) = &self.search_pane.batch else {
            return Vec::new();
        };
        // A stopping run no longer counts: nothing more installs.
        let header = if batch.stopping() && !batch.is_over() {
            "Stopping.".to_string()
        } else {
            format!("Installing {} of {}", batch.shown_position(), batch.total())
        };
        let mut lines = wrap_lines(
            &[Line::from(Span::styled(
                header,
                Style::default()
                    .fg(self.ui_theme.roles.text)
                    .add_modifier(Modifier::BOLD),
            ))],
            width,
        );
        lines.push(Line::from(""));
        let asking = batch.asking().map(|(row, _)| row.id.as_str());
        let (groups, shared) = self.batch_row_groups(batch.rows(), width, asking);
        let room = usize::from(height).saturating_sub(lines.len()).max(1);
        let total = groups.iter().map(Vec::len).sum::<usize>() + shared.len();
        if total <= room {
            lines.extend(groups.into_iter().flatten().chain(shared));
            return lines;
        }
        // Too many to show: keep the addon the screen is about in view, with
        // up to two rows above it, and fill the rest below.
        let focus = batch
            .focus_id()
            .and_then(|id| batch.rows().iter().position(|row| row.id == id))
            .unwrap_or(0);
        let height_of =
            |from: usize, to: usize| -> usize { groups[from..to].iter().map(Vec::len).sum() };
        let mut first = focus.saturating_sub(2);
        while first < focus && height_of(first, focus + 1) > room {
            first += 1;
        }
        // Near the end, show more done rows rather than leave room empty.
        while first > 0 && height_of(first - 1, groups.len()) + shared.len() <= room {
            first -= 1;
        }
        lines.extend(
            groups
                .into_iter()
                .skip(first)
                .flatten()
                .chain(shared)
                .take(room),
        );
        lines
    }

    /// How the marked addons' run went: what installed, what didn't and
    /// why, and what enter does now.
    fn batch_summary_lines(&self, summary: &BatchSummary, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let symbols = self.ui_theme.symbols;
        let installed = summary.installed.len();
        let kept_all = installed == 0 && summary.all_well();
        let (headline, color) = if kept_all {
            (
                format!(
                    "Kept your cop{}.",
                    if summary.skipped.len() == 1 {
                        "y"
                    } else {
                        "ies"
                    }
                ),
                roles.text,
            )
        } else if installed == summary.total && !summary.unrefreshed {
            (
                format!(
                    "{} Installed {installed} addon{}.",
                    symbols.done,
                    plural_suffix(installed)
                ),
                roles.green,
            )
        } else if installed == summary.total {
            (
                format!("! Installed {installed} addon{}.", plural_suffix(installed)),
                roles.amber,
            )
        } else if summary.all_well() {
            // The rest were copies you chose to keep: nothing went wrong.
            (
                format!(
                    "{} Installed {installed} of {}.",
                    symbols.done, summary.total
                ),
                roles.green,
            )
        } else if installed == 0 && summary.total == 1 {
            ("! Didn't install it.".to_string(), roles.red)
        } else if installed == 0 {
            (
                format!("! Installed none of the {} addons.", summary.total),
                roles.red,
            )
        } else {
            (
                format!("! Installed {installed} of {}.", summary.total),
                roles.amber,
            )
        };
        let mut lines = vec![
            Line::from(Span::styled(
                headline,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
        ];
        lines.extend(self.batch_rows_lines(&summary.rows, width));
        lines.push(Line::from(""));
        if installed > 0 {
            let title = Style::default().fg(roles.text).add_modifier(Modifier::BOLD);
            let (they, them) = if installed == 1 {
                ("It's", "it")
            } else {
                ("They're", "them")
            };
            // The list wasn't read again after one of them, so it may not show it yet.
            let listed = if summary.unrefreshed {
                String::new()
            } else {
                format!("{they} in your addon list now. ")
            };
            let reload = Line::from(vec![
                Span::raw(format!("  {listed}Reload the game interface (")),
                Span::styled("/reload", title),
                Span::raw(format!(") to use {them}.")),
            ]);
            lines.extend(wrap_lines_hanging(&[reload], width, 2));
            lines.push(Line::from(""));
        }
        let enter = self.finished_enter_label();
        let mut keys = self.body_keys_line(&[
            ("enter", enter.as_str(), true),
            ("esc", "back to my addons", false),
        ]);
        keys.spans.insert(0, Span::raw("  "));
        lines.push(keys);
        lines
    }

    /// What enter does once an install or a run is over: with addons still
    /// selected, it installs them. After a run those are the ones that failed
    /// or were never tried.
    pub(super) fn finished_enter_label(&self) -> String {
        let marked = self.search_pane.marks.len();
        if marked == 0 {
            return "install another".to_string();
        }
        match &self.search_pane.install_state {
            SearchInstallState::BatchDone(summary) if summary.failed.is_empty() => {
                "install the rest".to_string()
            }
            SearchInstallState::BatchDone(_) => "try again".to_string(),
            _ if marked == 1 => "install the selected one".to_string(),
            _ => format!("install the {marked} selected"),
        }
    }

    /// No results yet: the things you can type, or why a search found none.
    pub(super) fn search_empty_state_lines(&self) -> Vec<Line<'static>> {
        let muted = self.ui_theme.roles.muted;
        if let Some(query) = &self.search_pane.last_query {
            return vec![
                Line::from(Span::styled(
                    format!("No addons on Wago.io match \"{query}\"."),
                    Style::default()
                        .fg(self.ui_theme.roles.text)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  Check the spelling, or try fewer words. You can also paste a link to \
                     the addon's page.",
                    muted,
                )),
            ];
        }
        let example = |label: &str, text: &str| {
            Line::from(vec![
                Span::raw(format!("  {label:<22}")),
                Span::styled(text.to_string(), muted),
            ])
        };
        vec![
            Line::from(Span::styled("You can type or paste any of these:", muted)),
            Line::from(""),
            example("an addon name", "searches Wago.io"),
            example("a GitHub link", "github.com/BigWigsMods/LittleWigs"),
            example(
                "a WoWInterface link",
                "wowinterface.com/downloads/info4802-Pawn.html",
            ),
            example("a Wago.io link", "addons.wago.io/addons/details"),
            Line::from(vec![
                Span::styled(
                    "  elvui",
                    Style::default()
                        .fg(self.ui_theme.roles.text)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  or  "),
                Span::styled(
                    "tukui",
                    Style::default()
                        .fg(self.ui_theme.roles.text)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(" ".repeat(22 - 16)),
                Span::styled("finds ElvUI or Tukui", muted),
            ]),
        ]
    }

    pub(super) fn render_search_results_list(
        &self,
        area: Rect,
        buffer: &mut Buffer,
    ) -> Vec<SheetHit> {
        let pane = &self.search_pane;
        let result_count = pane.results.len();
        let focused = pane.results_focused();
        let mut show_above = false;
        let mut show_below = false;
        let mut window_start = 0;
        let mut window_end = 0;

        // Each "more" line takes a row from the window, which can bring in
        // the other: three passes always settle.
        for _ in 0..3 {
            // The header and the rule under it.
            let reserved_rows = 2 + u16::from(show_above) + u16::from(show_below);
            let visible_rows = area.height.saturating_sub(reserved_rows).max(1) as usize;
            let (start, end) = visible_search_result_window(
                result_count,
                pane.selected_result.filter(|_| focused),
                visible_rows,
            );
            window_start = start;
            window_end = end;
            show_above = window_start > 0;
            show_below = window_end < result_count;
        }

        let mut constraints = Vec::new();
        if show_above {
            constraints.push(Constraint::Length(1));
        }
        constraints.push(Constraint::Min(3));
        if show_below {
            constraints.push(Constraint::Length(1));
        }
        let areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area);
        let muted = self.ui_theme.roles.muted;
        let mut area_index = 0;
        if show_above {
            Widget::render(
                Paragraph::new(Line::from(Span::styled(
                    format!(
                        "↑ {} more result{} above",
                        window_start,
                        plural_suffix(window_start)
                    ),
                    muted,
                ))),
                areas[area_index],
                buffer,
            );
            area_index += 1;
        }
        let table_area = areas[area_index];
        area_index += 1;

        // Narrow sheets drop the author before anything else.
        let show_author = table_area.width >= 72;
        // Every result, not just the visible window, so the column keeps
        // its width while the list scrolls.
        let version_width = self.search_results_version_width(table_area.width, show_author, true);
        let rows = pane.results[window_start..window_end]
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let selected = focused && pane.selected_result == Some(window_start + index);
                self.search_result_row(result, selected, show_author, true, version_width)
            })
            .collect::<Vec<_>>();
        let table = Table::new(rows, search_table_widths(show_author, true, version_width))
            .header(self.search_header_row(show_author, true).bottom_margin(1))
            .column_spacing(2);
        let mut state = TableState::default();
        render_stateful(table, table_area, buffer, &mut state);
        for (result, y) in pane.results[window_start..window_end]
            .iter()
            .zip(table_area.y + 2..table_area.bottom())
        {
            self.place_result_picture(
                result,
                Rect::new(table_area.x, y, table_area.width, 1),
                buffer,
            );
        }
        // The rows start under the header and the rule.
        let hits = (window_start..window_end)
            .zip(table_area.y + 2..table_area.bottom())
            .map(|(index, y)| {
                SheetHit::new(
                    Rect::new(table_area.x, y, table_area.width, 1),
                    SheetTarget::Row(index),
                )
            })
            .collect();
        // A rule under the header, the same as the one above the preview.
        if table_area.height > 1 {
            buffer.set_string(
                table_area.x,
                table_area.y + 1,
                "─".repeat(usize::from(table_area.width.saturating_sub(2))),
                Style::default().fg(self.ui_theme.roles.border),
            );
        }

        if show_below {
            let remaining_below = result_count.saturating_sub(window_end);
            Widget::render(
                Paragraph::new(Line::from(Span::styled(
                    format!(
                        "↓ {} more result{} below",
                        remaining_below,
                        plural_suffix(remaining_below)
                    ),
                    muted,
                ))),
                areas[area_index],
                buffer,
            );
        }
        hits
    }

    /// The Version column's width for every result, so it keeps its width
    /// while the list scrolls.
    pub(super) fn search_results_version_width(
        &self,
        table_width: u16,
        show_author: bool,
        show_downloads: bool,
    ) -> u16 {
        let longest_version = self
            .search_pane
            .results
            .iter()
            .map(|result| result.version.as_deref().map_or(0, cells))
            .max()
            .unwrap_or(0);
        search_version_width(longest_version, table_width, show_author, show_downloads)
    }

    /// The results' column headings.
    pub(super) fn search_header_row(
        &self,
        show_author: bool,
        show_downloads: bool,
    ) -> Row<'static> {
        let heading = self.ui_theme.roles.muted.add_modifier(Modifier::BOLD);
        let mut header = vec![Cell::from(Span::styled(
            if self.pictures_on() {
                "      Addon"
            } else {
                "   Addon"
            },
            heading,
        ))];
        if show_author {
            header.push(Cell::from(Span::styled("Author", heading)));
        }
        if show_downloads {
            header.push(Cell::from(Span::styled("Downloads", heading)));
        }
        header.push(Cell::from(Span::styled("Version", heading)));
        Row::new(header)
    }

    /// One result's row: the cursor's bar, its mark, name, author,
    /// downloads and version.
    pub(super) fn search_result_row(
        &self,
        result: &WagoSearchResult,
        selected: bool,
        show_author: bool,
        show_downloads: bool,
        version_width: u16,
    ) -> Row<'static> {
        let pane = &self.search_pane;
        let author = result
            .owner
            .as_deref()
            .or_else(|| result.authors.first().map(String::as_str))
            .unwrap_or("");
        // The cursor's bar, then the dot of a marked row, or a check for
        // an addon you already have. Wago.io addons you have, linked or
        // not, can be marked, and then the dot wins; the Selected rail or
        // line says which ones reinstall, and the preview says you have
        // a copy.
        let marked = pane.is_marked(&result.id);
        let installed = match pane.known_entry(result) {
            Some(addon) => self.linked_known_addon(addon),
            None => self.installed_copy(result).is_some(),
        };
        let lemon = Style::default().fg(self.ui_theme.roles.lemon);
        let mark = if marked {
            Span::styled("●", lemon)
        } else if installed {
            Span::styled(
                // Simple symbols turn both ● and ✓ into *.
                if self.ui_theme.symbols.simple {
                    "+"
                } else {
                    "✓"
                },
                Style::default().fg(self.ui_theme.roles.green),
            )
        } else {
            Span::raw(" ")
        };
        let mut cells = vec![Cell::from(Line::from(vec![
            Span::styled(if selected { "▌" } else { " " }, lemon),
            mark,
            // A gap between the mark and the name, as in the addon list, and room for the
            // addon's picture.
            Span::raw(if self.pictures_on() { "    " } else { " " }),
            Span::styled(
                result.display_name.clone(),
                if selected {
                    Style::default()
                        .fg(self.ui_theme.roles.lemon)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.ui_theme.roles.text)
                },
            ),
        ]))];
        // Muted text is too faint on the tint, so a selected row's other
        // columns use the plain text color.
        let muted = if marked {
            Style::default().fg(self.ui_theme.roles.text)
        } else {
            self.ui_theme.roles.muted
        };
        if show_author {
            cells.push(Cell::from(Span::styled(author.to_string(), muted)));
        }
        if show_downloads {
            cells.push(Cell::from(Span::styled(
                format!(
                    "{:>9}",
                    result
                        .download_count
                        .map(format_download_count)
                        .unwrap_or_default()
                ),
                muted,
            )));
        }
        cells.push(Cell::from(Span::styled(
            self.search_version_text(
                result.version.as_deref().unwrap_or_default(),
                usize::from(version_width),
                selected,
            ),
            muted,
        )));
        // Selected rows are tinted, as in the addon list, in a tint that
        // reads on the sheet.
        Row::new(cells).style(if marked {
            self.ui_theme.roles.sheet_selected_row_style()
        } else {
            Style::default()
        })
    }

    /// A version as it shows in the Version column. One that does not fit
    /// is cut with an ellipsis. On the selected row it scrolls to show the
    /// whole of it, except under reduce motion, where it stays cut.
    fn search_version_text(&self, version: &str, width: usize, selected: bool) -> String {
        let cut = cut_with_ellipsis(version, width, self.ui_theme.symbols.ellipsis);
        if !selected || cells(version) <= width || self.ui_theme.reduce_motion {
            return cut;
        }
        self.search_marquee_live.set(true);
        let ticks = self
            .shell_ui
            .motion
            .tick_count
            .wrapping_sub(self.shell_ui.search_selection_tick);
        // The scroll moves by characters. Each frame is fitted by cells, so
        // a double-width character is never cut in half.
        let steps = marquee_steps(version, width);
        let offset = lemonup_core::marquee::marquee_offset(
            steps + width,
            width,
            ticks,
            MARQUEE_START_TICKS,
            MARQUEE_END_TICKS,
        );
        if offset == 0 {
            cut
        } else {
            fit_cells(version.chars().skip(offset), width)
        }
    }

    /// Under the results, for the one the cursor is on: its name, summary
    /// and what enter does if you already have it.
    pub(super) fn search_selected_preview_lines(&self, width: u16) -> Vec<Line<'static>> {
        if !self.search_pane.results_focused() {
            return Vec::new();
        }
        let Some(result) = self.search_pane.selected_result() else {
            return Vec::new();
        };
        let muted = self.ui_theme.roles.muted;
        let mut lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "─".repeat(usize::from(width.saturating_sub(2))),
                Style::default().fg(self.ui_theme.roles.border),
            )),
            Line::from(Span::styled(
                result.display_name.clone(),
                Style::default()
                    .fg(self.ui_theme.roles.text)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        // The suggestions have no downloads column, so the count is here.
        if self.search_pane.showing_suggestions
            && let Some(count) = result.download_count
        {
            let source = match self
                .search_pane
                .known_entry(result)
                .map(|addon| &addon.source)
            {
                Some(KnownSource::WowInterface { .. }) => "WoWInterface",
                Some(KnownSource::Tukui { .. }) => "TukUI",
                Some(KnownSource::GitHub { .. }) => "GitHub",
                _ => "Wago.io",
            };
            let noun = if count == 1 { "download" } else { "downloads" };
            lines.push(Line::from(Span::styled(
                format!("{} {noun} on {source}", format_download_count(count)),
                muted,
            )));
        }
        if let Some(addon) = self.search_pane.known_entry(result) {
            lines.extend(self.known_preview_lines(addon));
            return lines;
        }
        if let Some(pick) = self.search_pane.wago_pick_line(result) {
            lines.push(Line::from(pick.to_string()));
        }
        if let Some(summary) = result.summary.as_deref().filter(|text| !text.is_empty()) {
            lines.push(Line::from(summary.to_string()));
        }
        // With addons selected, enter installs those, so the line says what
        // selecting this one does instead.
        let selecting = self.selecting_says(result);
        let text = match self.installed_copy(result) {
            Some(InstalledCopy { linked: true }) => Some(format!(
                "You already have this one. {}",
                selecting.map_or_else(
                    || "Enter reinstalls it over your copy.".to_string(),
                    |when| format!("{when}, it reinstalls over your copy."),
                )
            )),
            Some(InstalledCopy { linked: false }) => Some(not_linked_copy_line(selecting)),
            None => None,
        };
        if let Some(text) = text {
            lines.push(Line::from(Span::styled(text, muted)));
        }
        lines
    }

    /// With addons selected, enter installs those, so a preview says what
    /// selecting `result` does: "Selected" when it is, "If you select it"
    /// when it isn't. None when nothing is selected and enter acts on it.
    fn selecting_says(&self, result: &WagoSearchResult) -> Option<&'static str> {
        let pane = &self.search_pane;
        if pane.marks.is_empty() {
            None
        } else if pane.is_marked(&result.id) {
            Some("Selected")
        } else {
            Some("If you select it")
        }
    }

    /// Whether a result is already in the addon list: linked to it on
    /// Wago.io, or a not linked addon with the same name.
    pub(super) fn installed_copy(&self, result: &WagoSearchResult) -> Option<InstalledCopy> {
        if self.tracked_wago_result_folder(result).is_some() {
            return Some(InstalledCopy { linked: true });
        }
        self.not_linked_named(&result.display_name)
            .then_some(InstalledCopy { linked: false })
    }

    /// Under a known addon's name: its Pick line, where it comes from, and
    /// the line about a copy that isn't linked when one has its name. A
    /// linked copy gets no line, because an install won't replace a linked
    /// addon's folders.
    pub(super) fn known_preview_lines(&self, addon: &KnownAddon) -> Vec<Line<'static>> {
        let muted = self.ui_theme.roles.muted;
        let link = match &addon.source {
            KnownSource::GitHub { owner, repo, .. } => format!("github.com/{owner}/{repo}"),
            KnownSource::WowInterface { id } => format!("wowinterface.com/downloads/info{id}"),
            KnownSource::Tukui { slug } => format!("tukui.org/{slug}"),
            KnownSource::CurseForgeOnly => {
                return vec![Line::from(Span::styled(
                    "Only on CurseForge. LemonUp can't install it.",
                    muted,
                ))];
            }
            // A Wago.io Pick shows as a Wago.io row, not a known one.
            KnownSource::Wago { .. } => return Vec::new(),
        };
        let mut lines = Vec::new();
        if let Some(pick) = &addon.pick {
            lines.push(Line::from(pick.clone()));
        }
        lines.push(Line::from(Span::styled(link, muted)));
        if !self.linked_known_addon(addon) && self.not_linked_named(&addon.name) {
            // With addons selected, enter installs those.
            let selecting = self
                .search_pane
                .selected_result()
                .and_then(|result| self.selecting_says(result));
            lines.push(Line::from(Span::styled(
                not_linked_copy_line(selecting),
                muted,
            )));
        }
        lines
    }

    /// Whether the cursor is on a known addon LemonUp can't install from
    /// here: a CurseForge-only entry, or one already linked, since an
    /// install won't replace a linked addon's folders. Enter does nothing
    /// there.
    pub(super) fn known_row_cannot_install(&self) -> bool {
        self.search_pane
            .selected_known_entry()
            .is_some_and(|addon| !self.known_addon_installable(addon))
    }

    pub(super) fn known_addon_installable(&self, addon: &KnownAddon) -> bool {
        known_direct_request(addon).is_some() && !self.linked_known_addon(addon)
    }

    /// Whether an addon in the list is linked to the known addon's GitHub
    /// repository, WoWInterface page or TukUI package.
    pub(super) fn linked_known_addon(&self, addon: &KnownAddon) -> bool {
        self.dashboard.items.iter().any(|item| {
            let url = item.source_url.as_deref();
            match &addon.source {
                KnownSource::GitHub { owner, repo, .. } => {
                    item.source == SourceKind::GitHub
                        && url.is_some_and(|url| github_url_names_repo(url, owner, repo))
                }
                KnownSource::WowInterface { id } => {
                    item.source == SourceKind::WowInterface
                        && url
                            .and_then(|url| {
                                crate::wowinterface::parse_wowinterface_target(url).ok()
                            })
                            .is_some_and(|linked| linked == id.to_string())
                }
                KnownSource::Tukui { slug } => {
                    item.source == SourceKind::Tukui
                        && [url, Some(item.folder.as_str())]
                            .into_iter()
                            .flatten()
                            .find_map(|value| crate::tukui::parse_tukui_target(value).ok())
                            .is_some_and(|linked| linked.eq_ignore_ascii_case(slug))
                }
                KnownSource::Wago { .. } | KnownSource::CurseForgeOnly => false,
            }
        })
    }

    /// Whether a "Not linked" addon has `name` as its name or folder.
    fn not_linked_named(&self, name: &str) -> bool {
        self.dashboard.items.iter().any(|item| {
            item.source == SourceKind::Manual
                && (item.name.eq_ignore_ascii_case(name) || item.folder.eq_ignore_ascii_case(name))
        })
    }

    pub(super) fn tracked_wago_result_folder(&self, result: &WagoSearchResult) -> Option<String> {
        let result_slug = wago_result_slug(result)?;
        self.dashboard
            .items
            .iter()
            .find(|item| {
                item.source == SourceKind::Wago
                    && item
                        .source_url
                        .as_deref()
                        .and_then(extract_wago_slug)
                        .is_some_and(|slug| slug.eq_ignore_ascii_case(&result_slug))
            })
            .map(|item| item.folder.clone())
    }
}
