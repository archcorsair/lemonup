//! Setup's screen: the header, the stepper, one page per step and the key
//! line, drawn without boxes like the addon list. The page only says what
//! is true right now: no status text in the footer, no key that does
//! nothing.

use super::pictures::{PictureId, PictureSize};
use super::render_dashboard::{WIDE_FRAME_MIN_WIDTH, shorten_path_middle, top_margin_rows};
use super::sheet::wrap_lines;
use super::*;
use crate::onboarding::{
    FoundState, MoreGamesState, NotFoundChoice, NotFoundState, PreferenceField, TypingState,
};

/// Columns before every line of the page.
const INDENT: &str = "   ";
/// The blank top margin, header (two rows), blank, stepper and the top rule: the rows
/// above the page and any question over it, in a window `height` rows tall.
fn above_page_rows(height: u16) -> u16 {
    top_margin_rows(height) + 5
}
/// Rule, blank, keys.
const BOTTOM_ROWS: u16 = 3;
/// The widest a text box gets.
const BOX_WIDTH: usize = 96;
/// Rows above the page's body: those above the page, then a blank, the title and a blank.
fn above_body_rows(height: u16) -> u16 {
    above_page_rows(height) + 3
}
/// The game the preview's pictures are asked for: Dungeon Journal is a Forever addon.
pub(super) const PREVIEW_FLAVOR: GameFlavor = GameFlavor::Forever;

/// The addons in the pictures preview: LemonUp's own picture, shipped with it, then two
/// addons whose pictures come from their source like any other, ElvUI's from TukUI and
/// Dungeon Journal's from Wago.io. Until one arrives (or offline, or without a Wago.io key)
/// it shows its initials, as an addon without a picture does.
fn preview_addons() -> [(&'static str, PictureId); 3] {
    [
        ("LemonUp", PictureId::Sample),
        ("ElvUI", PictureId::Tukui("elvui".to_string())),
        ("Dungeon Journal", PictureId::Wago("BKpE3yGE".to_string())),
    ]
}

/// The names of the found games as Setup lists them, and the width of their column: the
/// game each folder runs, with "PTR" or "Beta" for a test client. The column is `usual`
/// wide, or wider for a longer name ("TBC Anniversary PTR").
fn setup_game_names(installs: &[FoundInstall], usual: usize) -> (Vec<String>, usize) {
    let names = installs
        .iter()
        .map(|install| {
            GameFlavor::detect_from_path(&install.addons_dir).map_or_else(
                || "AddOns".to_string(),
                |game| lemonup_core::profiles::game_name_at(&install.addons_dir, game),
            )
        })
        .collect::<Vec<_>>();
    let width = names
        .iter()
        .map(|name| name.chars().count() + 1)
        .max()
        .unwrap_or(0)
        .max(usual);
    (names, width)
}

impl App {
    pub(super) fn draw_setup_frame(&mut self, frame: &mut Frame<'_>) {
        let roles = self.ui_theme.roles;
        let area = frame.area();
        frame.render_widget(
            Block::default().style(Style::default().bg(roles.background).fg(roles.text)),
            area,
        );
        frame.render_widget(
            Paragraph::new(self.setup_lines(area.width, area.height)),
            area,
        );
        self.place_preview_pictures(frame);
        // The key line is the last row, as on the addon list.
        if area.height > 0 {
            let keys = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            self.keep_last_row_out_of_the_padding(frame, keys);
        }
        // "Quit setup?" sits over the page, between the two rules.
        let top = above_page_rows(area.height).min(area.height);
        let region = Rect::new(
            area.x,
            area.y + top,
            area.width,
            area.height.saturating_sub(top + BOTTOM_ROWS),
        );
        self.render_question(frame, region);
    }

    /// The preview's pictures, while the pictures row is chosen and pictures are on. Before
    /// the question, which covers them.
    fn place_preview_pictures(&self, frame: &mut Frame<'_>) {
        let Some(first) = self.preview_first_row() else {
            return;
        };
        if !self.onboarding.draft.addon_pictures {
            return;
        }
        let area = frame.area();
        let x = area.x + u16::try_from(INDENT.len() + 2).unwrap_or(5);
        for (offset, (name, id)) in preview_addons().iter().enumerate() {
            let y = area.y + above_body_rows(area.height) + first + offset as u16;
            if y + BOTTOM_ROWS >= area.bottom() || x + 2 > area.right() {
                return;
            }
            self.pictures.place(
                id,
                name,
                Rect::new(x, y, 2, 1),
                frame.buffer_mut(),
                &self.ui_theme.roles,
                PictureSize::Row,
            );
        }
    }

    /// The page row of the preview's first addon, while the pictures row is chosen.
    fn preview_first_row(&self) -> Option<u16> {
        let offered = self.pictures_offered();
        // A problem saving takes the preview's place, so it always fits. "Set up another
        // game?" comes after the last step and has no preview.
        if self.onboarding.more_games.is_some()
            || self.onboarding.step != OnboardingStep::Preferences
            || self.onboarding.preference != PreferenceField::AddonPictures
            || !offered
            || self.onboarding.problem.is_some()
        {
            return None;
        }
        // The rows, a blank and the line that opens the preview.
        u16::try_from(self.onboarding.preference_fields(offered).len() + 2).ok()
    }

    /// Every row of the setup screen at `width` x `height`.
    pub(super) fn setup_lines(&self, width: u16, height: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let rule = Line::from(Span::styled(
            "─".repeat(usize::from(width)),
            Style::default().fg(roles.dim),
        ));
        let (title, mut body) = self.setup_page(width);
        let mut lines = vec![Line::from(""); usize::from(top_margin_rows(height))];
        lines.extend(self.setup_header_lines(width));
        lines.push(Line::from(""));
        lines.push(self.setup_stepper_line());
        lines.push(rule.clone());
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw(INDENT),
            Span::styled(
                title,
                Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(""));
        // The page gets what the rows above it and the key line leave.
        let space = usize::from(height)
            .saturating_sub(lines.len())
            .saturating_sub(usize::from(BOTTOM_ROWS));
        // More games than the page has rows: the list moves so the cursor's row shows.
        let cursor = match (&self.onboarding.more_games, &self.onboarding.phase) {
            (Some(more), _) => {
                // The words under a list that leaves them no room are left out rather
                // than cut in the middle of a sentence.
                if body.len() > space {
                    body.truncate(more.installs.len());
                }
                Some(more.selected)
            }
            (None, OnboardingPhase::Found(found))
                if self.onboarding.step == OnboardingStep::FindGame =>
            {
                Some(found.selected)
            }
            _ => None,
        };
        let above = cursor.map_or(0, |row| (row + 1).saturating_sub(space));
        lines.extend(body.into_iter().skip(above).take(space));
        let filled = usize::from(height.saturating_sub(BOTTOM_ROWS));
        while lines.len() < filled {
            lines.push(Line::from(""));
        }
        lines.push(rule);
        lines.push(Line::from(""));
        lines.push(self.dashboard_key_line(width));
        lines
    }

    /// "Welcome. Let's get your addons set up." and "Step 1 of 3", beside
    /// the logo (the short one below 110 columns).
    fn setup_header_lines(&self, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        // Adding a game is only the game step, with no welcome.
        let welcome = if self.onboarding.more_games.is_some() {
            [
                Span::styled(
                    format!("{} is set up.", self.game_client_label()),
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" One more question.", roles.muted),
            ]
        } else if self.games.adding {
            [
                Span::styled(
                    "Add another game.".to_string(),
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    " Pick the install LemonUp should look after too.",
                    roles.muted,
                ),
            ]
        } else {
            [
                Span::styled(
                    "Welcome.".to_string(),
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Let's get your addons set up.", roles.muted),
            ]
        };
        let mut step = Vec::new();
        // The steps are done once "Set up another game?" shows.
        let stepping = !self.games.adding && self.onboarding.more_games.is_none();
        if stepping {
            step.push(Span::styled(
                format!(
                    "Step {} of {}",
                    self.onboarding.step.index() + 1,
                    OnboardingStep::ALL.len()
                ),
                roles.muted,
            ));
        }
        if !self.runtime.is_default_profile() && stepping {
            step.push(Span::styled("   Profile: ", roles.muted));
            step.push(Span::styled(
                self.runtime.profile_name.clone(),
                Style::default()
                    .fg(roles.amber)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let (mut first, mut second) =
            if width >= WIDE_FRAME_MIN_WIDTH && !self.ui_theme.symbols.simple {
                let mut first = vec![Span::raw(" ")];
                first.extend(self.fruit_gradient_logo_line(LOGO_FULL[0]).spans);
                first.push(Span::raw("    "));
                let mut second = vec![Span::raw(" ")];
                second.extend(self.fruit_gradient_logo_line(LOGO_FULL[1]).spans);
                second.push(Span::raw("    "));
                (first, second)
            } else {
                let mut first = vec![Span::raw(" ")];
                first.extend(self.short_logo_spans());
                first.push(Span::raw("  "));
                (first, vec![Span::raw(" ")])
            };
        first.extend(welcome);
        second.extend(step);
        vec![Line::from(first), Line::from(second)]
    }

    /// `● Find your game  ───  ○ Wago.io  ───  ○ Preferences`.
    fn setup_stepper_line(&self) -> Line<'static> {
        let roles = self.ui_theme.roles;
        // Every step is done once "Set up another game?" shows.
        let current = if self.onboarding.more_games.is_some() {
            OnboardingStep::ALL.len()
        } else {
            self.onboarding.step.index()
        };
        let mut spans = vec![Span::raw(INDENT)];
        // Adding a game has only the game step.
        let steps = if self.games.adding { 1 } else { usize::MAX };
        for step in OnboardingStep::ALL.into_iter().take(steps) {
            if step.index() > 0 {
                spans.push(Span::styled("  ───  ", Style::default().fg(roles.dim)));
            }
            if step.index() < current {
                spans.push(Span::styled(
                    format!("{} ", self.ui_theme.symbols.done),
                    Style::default().fg(roles.green),
                ));
                spans.push(Span::styled(step.label(), roles.muted));
            } else if step.index() == current {
                spans.push(Span::styled(
                    format!("● {}", step.label()),
                    Style::default()
                        .fg(roles.lemon)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(format!("○ {}", step.label()), roles.muted));
            }
        }
        Line::from(spans)
    }

    /// The page's title and the lines under it, indented.
    fn setup_page(&self, width: u16) -> (String, Vec<Line<'static>>) {
        let (title, body) = match (&self.onboarding.more_games, self.onboarding.step) {
            (Some(more), _) => self.more_games_page(more, width),
            (None, OnboardingStep::FindGame) => self.find_game_page(width),
            (None, OnboardingStep::Wago) => self.wago_page(width),
            (None, OnboardingStep::Preferences) => self.preferences_page(width),
        };
        let body = body
            .into_iter()
            .map(|line| {
                let mut spans = vec![Span::raw(INDENT)];
                spans.extend(line.spans);
                Line::from(spans)
            })
            .collect();
        (title, body)
    }

    /// Room for text after the indent, keeping a column free on the right.
    fn setup_text_width(width: u16) -> u16 {
        width.saturating_sub(u16::try_from(INDENT.len()).unwrap_or(3) + 1)
    }

    fn setup_prose(&self, text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
        wrap_lines(
            &[Line::from(Span::styled(text.to_string(), style))],
            Self::setup_text_width(width),
        )
    }

    fn find_game_page(&self, width: u16) -> (String, Vec<Line<'static>>) {
        let roles = self.ui_theme.roles;
        let mut lines = Vec::new();
        if let Some((notice, is_error)) = self.startup_notice.as_ref() {
            let color = if *is_error { roles.amber } else { roles.green };
            lines.extend(self.setup_prose(
                &notice.replace(" | ", " · "),
                Style::default().fg(color),
                width,
            ));
            lines.push(Line::from(""));
        }
        let title = match &self.onboarding.phase {
            OnboardingPhase::Bootstrapping | OnboardingPhase::QuickChecking => {
                lines.push(Line::from(vec![
                    Span::styled(self.spinner_frame(), Style::default().fg(roles.lemon)),
                    Span::raw(" Checking the usual install places"),
                ]));
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    "This usually takes a few seconds.",
                    roles.muted,
                )));
                "Looking for World of Warcraft…".to_string()
            }
            OnboardingPhase::DeepScanning(progress) => {
                lines.push(Line::from(vec![
                    Span::styled(self.spinner_frame(), Style::default().fg(roles.lemon)),
                    Span::raw(format!(
                        " Checked {} folder{} {}",
                        group_thousands(progress.dirs_scanned),
                        plural_suffix(progress.dirs_scanned),
                        self.setup_scan_place()
                    )),
                ]));
                let room = usize::from(Self::setup_text_width(width)).saturating_sub(2);
                lines.push(Line::from(Span::styled(
                    format!(
                        "  {}",
                        shorten_path_middle(
                            &friendly_path(Path::new(&progress.current_path)),
                            room
                        )
                    ),
                    roles.muted,
                )));
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    if self.setup_scan_is_home() {
                        "This usually takes a few seconds."
                    } else {
                        "This can take a few minutes."
                    },
                    roles.muted,
                )));
                "Looking for World of Warcraft…".to_string()
            }
            OnboardingPhase::Found(found) => {
                lines.extend(self.found_lines(found, width));
                if width >= WIDE_FRAME_MIN_WIDTH {
                    "Found World of Warcraft. Which game version should LemonUp look after?"
                        .to_string()
                } else {
                    "Found World of Warcraft. Which game version?".to_string()
                }
            }
            OnboardingPhase::NotFound(not_found) => {
                lines.extend(self.not_found_lines(not_found, width));
                "Couldn't find World of Warcraft".to_string()
            }
            OnboardingPhase::Typing(typing) => {
                lines.extend(self.typing_lines(typing, width));
                "Where is World of Warcraft?".to_string()
            }
        };
        (title, lines)
    }

    /// Where the search is looking: "in your home folder", "in /mnt".
    fn setup_scan_place(&self) -> String {
        let root = &self.onboarding.scan_root;
        if self.setup_scan_is_home() {
            "in your home folder".to_string()
        } else if root.parent().is_none() && root.has_root() && !cfg!(windows) {
            "on the whole computer".to_string()
        } else {
            format!("in {}", friendly_path(root))
        }
    }

    fn setup_scan_is_home(&self) -> bool {
        home_folder().is_some_and(|home| paths_match(&home, &self.onboarding.scan_root))
    }

    /// "Set up another game?": the other games found, each with a box that
    /// space marks, laid out like step 1's list.
    fn more_games_page(&self, more: &MoreGamesState, width: u16) -> (String, Vec<Line<'static>>) {
        let roles = self.ui_theme.roles;
        let wide = width >= WIDE_FRAME_MIN_WIDTH;
        let (name_width, gap) = if wide { (18, 6) } else { (16, 4) };
        let (names, name_width) = setup_game_names(&more.installs, name_width);
        let count_width = more
            .installs
            .iter()
            .map(|install| addon_count_label(install.addons).chars().count())
            .max()
            .unwrap_or(0);
        // The cursor's bar, the box and a blank come before the name.
        let path_room = usize::from(Self::setup_text_width(width))
            .saturating_sub(2 + 4 + name_width + count_width + gap);
        let mut lines = Vec::new();
        for (index, install) in more.installs.iter().enumerate() {
            let selected = more.selected == index;
            let marked = more.marked.get(index).copied().unwrap_or(false);
            let name = &names[index];
            let game_dir = install
                .addons_dir
                .ancestors()
                .nth(2)
                .unwrap_or(&install.addons_dir);
            let count = addon_count_label(install.addons);
            let mut spans = self.setup_choice_marker(selected);
            spans.push(if marked {
                Span::styled("[x] ", Style::default().fg(roles.lemon))
            } else {
                Span::styled("[ ] ", roles.muted)
            });
            spans.push(Span::styled(
                format!("{name:<name_width$}"),
                self.setup_choice_style(selected),
            ));
            spans.push(Span::styled(
                format!("{count:>count_width$}"),
                if install.addons == 0 {
                    roles.muted
                } else {
                    Style::default().fg(roles.text)
                },
            ));
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(
                shorten_path_middle(&friendly_path(game_dir), path_room),
                roles.muted,
            ));
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(""));
        lines.extend(self.setup_prose(
            "Each game has its own addon list and backups. They share the Wago.io key, theme \
             and addon icons you just chose.",
            roles.muted,
            width,
        ));
        lines.extend(self.setup_prose(
            "You can also add a game later: press p on the addon list.",
            roles.muted,
            width,
        ));
        ("Set up another game?".to_string(), lines)
    }

    fn found_lines(&self, found: &FoundState, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let wide = width >= WIDE_FRAME_MIN_WIDTH;
        let (name_width, gap) = if wide { (18, 6) } else { (16, 4) };
        let (names, name_width) = setup_game_names(&found.installs, name_width);
        let count_width = found
            .installs
            .iter()
            .map(|install| addon_count_label(install.addons).chars().count())
            .max()
            .unwrap_or(0);
        let path_room = usize::from(Self::setup_text_width(width))
            .saturating_sub(2 + name_width + count_width + gap);
        let mut lines = Vec::new();
        for (index, install) in found.installs.iter().enumerate() {
            let selected = found.selected == index;
            let guarded = self.is_guarded_path(&install.addons_dir);
            let client = &names[index];
            let game_dir = install
                .addons_dir
                .ancestors()
                .nth(2)
                .unwrap_or(&install.addons_dir);
            let count = addon_count_label(install.addons);
            let mut spans = self.setup_choice_marker(selected);
            spans.push(Span::styled(
                format!("{client:<name_width$}"),
                self.setup_choice_style(selected),
            ));
            spans.push(Span::styled(
                format!("{count:>count_width$}"),
                if install.addons == 0 || guarded {
                    roles.muted
                } else {
                    Style::default().fg(roles.text)
                },
            ));
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(
                shorten_path_middle(&friendly_path(game_dir), path_room),
                roles.muted,
            ));
            lines.push(Line::from(spans));
        }
        let selected = found.selected_install().is_none();
        let mut spans = self.setup_choice_marker(selected);
        spans.push(Span::styled(
            format!(
                "{:<width$}",
                "Somewhere else…",
                width = name_width + count_width + gap
            ),
            self.setup_choice_style(selected),
        ));
        spans.push(Span::styled(
            "type or paste a different folder",
            roles.muted,
        ));
        lines.push(Line::from(spans));
        lines.push(Line::from(""));
        if found
            .selected_install()
            .is_some_and(|install| self.is_guarded_path(&install.addons_dir))
        {
            lines.extend(self.setup_prose(
                "This profile can't use your main AddOns folder. Choose a test copy instead.",
                Style::default().fg(roles.amber),
                width,
            ));
            lines.push(Line::from(""));
        }
        let right_after = self.games_to_set_up_right_after(found);
        if right_after > 0 {
            // First setup: the others can be set up right after this one.
            let muted = roles.muted;
            lines.push(Line::from(Span::styled(
                "Choose the game to set up first.",
                muted,
            )));
            lines.push(Line::from(Span::styled(
                if right_after > 1 {
                    "You can add the others right after, or later."
                } else {
                    "You can add the other one right after, or later."
                },
                muted,
            )));
        } else if found.installs.len() > 1 {
            let muted = roles.muted;
            lines.push(Line::from(Span::styled(
                "LemonUp looks after one game version at a time.",
                muted,
            )));
            let others = if found.installs.len() > 2 {
                "You can add the others later: "
            } else {
                "You can add the other one later: "
            };
            let mut later = vec![
                Span::styled(others, muted),
                Span::styled(
                    "lemonup.org/getting-started",
                    Style::default().fg(roles.blue),
                ),
            ];
            if wide {
                later.push(Span::styled(" shows how.", muted));
            }
            lines.push(Line::from(later));
        }
        lines
    }

    fn not_found_lines(&self, not_found: &NotFoundState, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let label_width = if width >= WIDE_FRAME_MIN_WIDTH {
            36
        } else {
            32
        };
        let mut lines = self.setup_prose(&not_found.note, roles.muted, width);
        lines.push(Line::from(""));
        let detail_room =
            usize::from(Self::setup_text_width(width)).saturating_sub(2 + label_width);
        for (index, choice) in not_found.choices.iter().enumerate() {
            let selected = not_found.selected == index;
            let (label, detail) = not_found_choice_text(choice);
            let mut spans = self.setup_choice_marker(selected);
            spans.push(Span::styled(
                format!("{label:<label_width$}"),
                self.setup_choice_style(selected),
            ));
            spans.push(Span::styled(
                truncate_text(&detail, detail_room),
                roles.muted,
            ));
            lines.push(Line::from(spans));
        }
        lines
    }

    fn typing_lines(&self, typing: &TypingState, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let text = Style::default().fg(roles.text).add_modifier(Modifier::BOLD);
        let caret = Style::default().fg(roles.lemon);
        let mut lines = self.setup_box_lines(
            "Game folder",
            &self.onboarding.folder_box,
            text,
            caret,
            None,
            width,
        );
        if let Some(error) = &typing.error {
            // The first sentence says what is wrong, the rest what to do.
            let (problem, help) = match error.split_once(". ") {
                Some((problem, help)) => (format!("{problem}."), format!(" {help}")),
                None => (error.clone(), String::new()),
            };
            lines.extend(wrap_lines(
                &[Line::from(vec![
                    Span::styled(
                        "! ",
                        Style::default().fg(roles.red).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(problem, Style::default().fg(roles.red)),
                    Span::styled(help, roles.muted),
                ])],
                Self::setup_text_width(width),
            ));
        }
        lines.push(Line::from(""));
        lines.extend(self.setup_prose(
            "Any folder of the game works: LemonUp finds the AddOns folder inside it.",
            roles.muted,
            width,
        ));
        lines
    }

    fn wago_page(&self, width: u16) -> (String, Vec<Line<'static>>) {
        let roles = self.ui_theme.roles;
        let mut lines = self.setup_prose(
            "Wago.io is one of the sites LemonUp gets addons from. Searching it, and updating \
             addons that came from it, needs your own Wago.io key. Wago gives one to its \
             Patreon supporters:",
            Style::default().fg(roles.text),
            width,
        );
        lines.push(Line::from(Span::styled(
            "addons.wago.io/patreon",
            Style::default().fg(roles.blue),
        )));
        lines.push(Line::from(""));
        lines.extend(self.setup_prose(
            "Addons from GitHub, WoWInterface and TukUI work without a key.",
            roles.muted,
            width,
        ));
        lines.extend(self.setup_prose(
            "A GitHub token in Settings raises GitHub's limit of 60 requests an hour.",
            roles.muted,
            width,
        ));
        lines.push(Line::from(""));
        lines.extend(self.setup_box_lines(
            "Wago.io key",
            &self.onboarding.key_box.masked('•'),
            Style::default().fg(roles.text),
            Style::default().fg(roles.lemon),
            Some(" paste your key here, or leave empty"),
            width,
        ));
        lines.push(Line::from(Span::styled(
            "You can add or change it later in Settings.",
            roles.muted,
        )));
        ("Wago.io key (you can skip this)".to_string(), lines)
    }

    fn preferences_page(&self, width: u16) -> (String, Vec<Line<'static>>) {
        let roles = self.ui_theme.roles;
        let label_width = if width >= WIDE_FRAME_MIN_WIDTH {
            49
        } else {
            42
        };
        let mut lines = Vec::new();
        for field in self.onboarding.preference_fields(self.pictures_offered()) {
            let selected = field == self.onboarding.preference;
            let mut spans = self.setup_choice_marker(selected);
            spans.push(Span::styled(
                format!("{:<label_width$}", field.label()),
                self.setup_choice_style(selected),
            ));
            let arrow = Style::default().fg(roles.dim);
            spans.push(Span::styled("‹ ", arrow));
            spans.push(Span::styled(
                self.setup_preference_value(field),
                if selected {
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(roles.text)
                },
            ));
            spans.push(Span::styled(" ›", arrow));
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(""));
        let pictures_row =
            self.onboarding.preference == PreferenceField::AddonPictures && self.pictures_offered();
        if self.preview_first_row().is_some() {
            lines.extend(self.pictures_preview_lines(width));
        } else if pictures_row {
            // A problem saving shows in the preview's place, just below the rows.
        } else {
            lines.extend(self.setup_prose(
                "Game settings are your keybinds, macros and addon setups (the game's WTF folder).",
                roles.muted,
                width,
            ));
            lines.extend(self.setup_prose(
                "A backup lets you put them back if an update breaks something.",
                roles.muted,
                width,
            ));
        }
        if let Some(problem) = &self.onboarding.problem {
            lines.push(Line::from(""));
            lines.extend(wrap_lines(
                &[Line::from(vec![
                    Span::styled(
                        "! ",
                        Style::default().fg(roles.red).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(problem.clone(), Style::default().fg(roles.red)),
                ])],
                Self::setup_text_width(width),
            ));
        }
        (
            "Last step. These are good defaults; change them any time in Settings.".to_string(),
            lines,
        )
    }

    /// What the addon list looks like with pictures on or off, as ←/→ changes it: a line,
    /// three addons (their pictures are placed over the blanks before each name when the
    /// frame is drawn) and where pictures come from.
    fn pictures_preview_lines(&self, width: u16) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let on = self.onboarding.draft.addon_pictures;
        let mut lines = vec![Line::from(Span::styled(
            "Your addon list will look like this:",
            roles.muted,
        ))];
        for (name, _) in preview_addons() {
            // Two cells for the picture and a blank, as in the addon list.
            lines.push(Line::from(vec![
                Span::raw(if on { "     " } else { "  " }),
                Span::styled(name, Style::default().fg(roles.text)),
            ]));
        }
        lines.push(Line::from(""));
        let note = if on {
            "Icons come from Wago.io, WoWInterface, TukUI and GitHub. An addon without one \
             shows its initials."
        } else {
            "No icons: the list shows names only."
        };
        lines.extend(self.setup_prose(note, roles.muted, width));
        lines
    }

    /// A preference's value, in the words the Settings sheet uses.
    fn setup_preference_value(&self, field: PreferenceField) -> String {
        let field = match field {
            PreferenceField::Theme => ConfigField::Theme,
            PreferenceField::AddonPictures => ConfigField::AddonPictures,
            PreferenceField::BackupWtf => ConfigField::BackupWtf,
            PreferenceField::BackupRetention => ConfigField::BackupRetention,
        };
        self.look_value_text(&self.onboarding.draft, field)
    }

    /// `▌ ` on the chosen row, two spaces on the others.
    fn setup_choice_marker(&self, selected: bool) -> Vec<Span<'static>> {
        vec![Span::styled(
            if selected { "▌ " } else { "  " },
            Style::default().fg(self.ui_theme.roles.lemon),
        )]
    }

    fn setup_choice_style(&self, selected: bool) -> Style {
        let style = Style::default().fg(self.ui_theme.roles.text);
        if selected {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }

    /// A text box with its name in the top border, as wide as the page
    /// allows. It always has focus here, so the cursor shows. `hint` shows
    /// in the empty box, after the cursor.
    fn setup_box_lines(
        &self,
        name: &str,
        input: &TextInput,
        text: Style,
        caret: Style,
        hint: Option<&str>,
        width: u16,
    ) -> Vec<Line<'static>> {
        let roles = self.ui_theme.roles;
        let border = Style::default().fg(roles.lemon);
        let outer = usize::from(Self::setup_text_width(width)).clamp(10, BOX_WIDTH);
        let inner = outer - 4;
        let mut spans = input.spans(inner, text, caret, true);
        if input.is_empty()
            && let Some(hint) = hint
        {
            spans.push(Span::styled(
                truncate_text(hint, inner.saturating_sub(1)),
                roles.muted,
            ));
        }
        let used: usize = spans.iter().map(|span| span.width()).sum();
        let top_fill = outer.saturating_sub(name.chars().count() + 5);
        let mut middle = vec![Span::styled("│ ", border)];
        middle.extend(spans);
        middle.push(Span::raw(" ".repeat(inner.saturating_sub(used))));
        middle.push(Span::styled(" │", border));
        vec![
            Line::from(vec![
                Span::styled("┌─ ", border),
                Span::styled(
                    name.to_string(),
                    Style::default().fg(roles.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {}┐", "─".repeat(top_fill)), border),
            ]),
            Line::from(middle),
            Line::from(Span::styled(format!("└{}┘", "─".repeat(outer - 2)), border)),
        ]
    }
}

/// A not-found choice's label and the muted text after it.
fn not_found_choice_text(choice: &NotFoundChoice) -> (String, String) {
    match choice {
        NotFoundChoice::TypeFolder => (
            "Type or paste the game folder".to_string(),
            format!("for example {}", example_game_folder()),
        ),
        NotFoundChoice::Search(root) if cfg!(windows) => (
            format!("Search drive {}", root.display()),
            "can take a few minutes".to_string(),
        ),
        NotFoundChoice::Search(root) if root.parent().is_none() => (
            "Search the whole computer".to_string(),
            "can take a few minutes".to_string(),
        ),
        NotFoundChoice::Search(root) => ("Search another drive".to_string(), friendly_path(root)),
    }
}

fn example_game_folder() -> &'static str {
    if cfg!(windows) {
        r"C:\Program Files (x86)\World of Warcraft"
    } else if cfg!(target_os = "macos") {
        "/Applications/World of Warcraft"
    } else {
        "~/Games/World of Warcraft"
    }
}

/// `1284` as "1,284".
pub(super) fn group_thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}
