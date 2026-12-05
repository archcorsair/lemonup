//! Addon pictures in the TUI: the Settings row, the small pictures before names, the box an
//! addon without a picture shows, and pictures placed only where nothing covers them.

use super::*;
use crate::app::ConfigRowKind;
use crate::app::pictures::{PictureId, Support};

/// The addon list in a terminal that draws kitty pictures.
fn app() -> App {
    let mut app = app_for_tests(ShellMode::Dashboard);
    app.pictures.assume_kitty();
    app
}

fn row_with<'a>(rows: &'a [String], text: &str) -> &'a str {
    rows.iter()
        .find(|row| row.contains(text))
        .unwrap_or_else(|| panic!("no row with {text}:\n{}", rows.join("\n")))
}

/// The columns of `row` from `start`, `count` of them.
fn columns(row: &str, start: usize, count: usize) -> String {
    row.chars().skip(start).take(count).collect()
}

fn frame_text(app: &mut App, width: u16, height: u16) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn settings_has_an_addon_pictures_row_that_is_off_where_the_terminal_cant_show_them() {
    assert_eq!(ConfigField::AddonPictures.label(), "Addon icons");
    assert_eq!(ConfigField::AddonPictures.kind(), ConfigRowKind::Toggle);
    let at = |field| {
        ConfigField::ALL
            .iter()
            .position(|candidate| *candidate == field)
            .expect("row")
    };
    // With the other settings of how LemonUp looks.
    assert_eq!(
        at(ConfigField::AddonPictures),
        at(ConfigField::TerminalProgress) + 1
    );

    // A terminal that draws them: on, and enter turns them off.
    let mut app = app();
    assert!(app.config_pane.draft.addon_pictures);
    assert!(!app.look_setting_forced(ConfigField::AddonPictures));
    assert_eq!(
        app.look_value_text(&app.config_pane.draft, ConfigField::AddonPictures),
        "On"
    );
    app.config_pane.selected_field = at(ConfigField::AddonPictures);
    let off = app.config_pane.toggle_selected();
    assert!(!off.draft.addon_pictures);

    // One that doesn't, or tmux: Off whatever is saved, and the row says why.
    let mut plain = app_for_tests(ShellMode::Dashboard);
    assert_eq!(plain.pictures.support(), Support::Unknown);
    assert!(plain.look_setting_forced(ConfigField::AddonPictures));
    assert_eq!(
        plain.look_value_text(&plain.config_pane.draft, ConfigField::AddonPictures),
        "Off"
    );
    open_overlay(&mut plain, DetailMode::Config, OverlayKind::Config);
    select_config_field(&mut plain, ConfigField::AddonPictures);
    let narrow = render_rows(&mut plain, 80, 24).join("\n");
    assert!(
        narrow.contains("off, because this terminal can't show icons"),
        "{narrow}"
    );
    plain
        .pictures
        .detect(|name| (name == "TMUX").then(|| "/tmp/tmux".to_string()));
    let narrow = render_rows(&mut plain, 80, 24).join("\n");
    assert!(narrow.contains("inside tmux or screen"), "{narrow}");
}

#[test]
fn pictures_off_at_start_leave_the_terminal_unasked_and_turn_on_from_the_next_start() {
    let mut app = app_for_tests(ShellMode::Dashboard);
    app.config_pane.draft.addon_pictures = false;
    // Off: the terminal isn't asked (which would write to it and read its answer here), in
    // a terminal that may draw them.
    app.detect_pictures_with(|_| None);
    assert_eq!(app.pictures.support(), Support::NotAsked);
    assert!(!app.look_setting_forced(ConfigField::AddonPictures));
    assert_eq!(
        app.look_value_text(&app.config_pane.draft, ConfigField::AddonPictures),
        "Off"
    );
    app.config_pane.draft.addon_pictures = true;
    assert_eq!(
        app.look_value_text(&app.config_pane.draft, ConfigField::AddonPictures),
        "On next start"
    );
    assert!(!app.pictures_on());
    open_overlay(&mut app, DetailMode::Config, OverlayKind::Config);
    select_config_field(&mut app, ConfigField::AddonPictures);
    let narrow = render_rows(&mut app, 80, 24).join("\n");
    assert!(narrow.contains("from the next start"), "{narrow}");
}

#[test]
fn the_addon_list_shows_a_picture_before_each_name_only_while_pictures_are_on() {
    // Without pictures the name starts after the gutter.
    let mut plain = app_for_tests(ShellMode::Dashboard);
    let rows = render_rows(&mut plain, 80, 24);
    assert_eq!(columns(row_with(&rows, "First"), 5, 5), "First");
    assert_eq!(columns(row_with(&rows, "Addon"), 5, 5), "Addon");

    // With them, the name moves over for a picture: here the box of an addon without one,
    // its initials.
    let mut app = app();
    for (width, height) in [(80, 24), (160, 48)] {
        let rows = render_rows(&mut app, width, height);
        let first = row_with(&rows, "First");
        assert_eq!(columns(first, 5, 8), "Fi First", "{}", rows.join("\n"));
        assert_eq!(columns(row_with(&rows, "Addon"), 8, 5), "Addon");
    }

    // Turned off in Settings: as before.
    app.config_pane.draft.addon_pictures = false;
    let rows = render_rows(&mut app, 80, 24);
    assert_eq!(columns(row_with(&rows, "First"), 5, 5), "First");
}

#[test]
fn details_shows_the_addons_picture_or_its_box_on_top() {
    let mut app = app();
    let index = app
        .dashboard
        .rows
        .iter()
        .position(|row| row.folder == "First")
        .expect("row");
    app.dashboard.list_state.select(Some(index));
    app.apply(AppAction::SetInspectOverlay(true));
    // As a sheet at 80x24 and docked beside the list in a wide window.
    for (width, height) in [(80, 24), (160, 48)] {
        let rows = render_rows(&mut app, width, height);
        let text = rows.join("\n");
        assert!(text.contains("╭────────────╮"), "{text}");
        assert!(text.contains("│     Fi     │"), "{text}");
        assert!(text.contains("╰────────────╯"), "{text}");
    }
    // Pictures off: no box.
    app.config_pane.draft.addon_pictures = false;
    let text = render_rows(&mut app, 80, 24).join("\n");
    assert!(!text.contains("│     Fi     │"), "{text}");
}

#[test]
fn install_rows_and_preview_show_pictures_placed_only_where_nothing_covers_them() {
    let mut app = app();
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.results = vec![WagoSearchResult {
        id: "pictured".to_string(),
        display_name: "Pictured Addon".to_string(),
        summary: Some("Has a picture".to_string()),
        owner: Some("Owner".to_string()),
        authors: vec!["Owner".to_string()],
        website_url: None,
        download_count: Some(10),
        version: Some("1.0.0".to_string()),
    }];
    app.search_pane.selected_result = Some(0);
    app.search_pane.last_query = Some("pictured".to_string());

    // Not here yet: its initials, and the heading moves over with the names.
    let rows = render_rows(&mut app, 120, 40);
    let row = row_with(&rows, "Pictured Addon");
    assert!(row.contains("▌  PA Pictured Addon"), "{}", rows.join("\n"));
    assert!(rows.iter().any(|row| row.contains("      Addon")));

    // Arrived: the row and the preview each send it to the terminal (`a=T` starts a picture).
    app.pictures
        .assume_ready(&PictureId::Wago("pictured".to_string()));
    let text = frame_text(&mut app, 120, 40);
    assert_eq!(text.matches("\u{1b}_Gq=2,i=").count(), 2, "{text:?}");
}

#[test]
fn a_question_over_the_list_keeps_its_pictures_off() {
    let mut app = app();
    let index = (app.dashboard.items.iter())
        .position(|item| item.folder == "Third")
        .expect("item");
    app.dashboard.items[index].source_url = Some("https://addons.wago.io/addons/third".to_string());
    app.pictures
        .assume_ready(&PictureId::Wago("third".to_string()));
    let text = frame_text(&mut app, 80, 24);
    assert_eq!(text.matches("\u{1b}_Gq=2,i=").count(), 1, "{text:?}");
    // Asked whether to delete it: the dimmed list shows its initials, not the picture.
    let row = (app.dashboard.rows.iter())
        .position(|row| row.folder == "Third")
        .expect("row");
    app.dashboard.list_state.select(Some(row));
    for action in app.update(AppMessage::DashboardRequestDelete) {
        app.apply(action);
    }
    assert!(app.active_question().is_some());
    let text = frame_text(&mut app, 80, 24);
    assert!(!text.contains('\u{10EEEE}'), "{text:?}");
    // Third is the cursor's row; the question covers its name.
    let rows = render_rows(&mut app, 80, 24);
    assert!(
        row_with(&rows, "▌").starts_with("▌    Th "),
        "{}",
        rows.join("\n")
    );
}

#[test]
fn setup_preview_pictures_on_their_way_keep_the_screen_drawing_with_pictures_off_in_settings() {
    let temp = tempdir().expect("tempdir");
    let (paths, retail, _forever) = two_client_profile(temp.path());
    std::fs::remove_file(&paths.config_file).expect("start without a config");
    let mut app = App::bootstrap(
        paths,
        AppRuntime::new(DEFAULT_PROFILE.to_string(), None, Vec::new()),
    )
    .expect("bootstrap");
    app.onboarding = app.onboarding.choose_install(&retail);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.onboarding.step, OnboardingStep::Preferences);
    app.pictures.assume_kitty();
    // Off in Settings, on in setup's preview, which loads its pictures.
    app.config_pane.draft.addon_pictures = false;
    app.onboarding.draft.addon_pictures = true;
    // The game was found, so setup itself has nothing moving.
    app.onboarding.phase =
        crate::onboarding::OnboardingPhase::Found(crate::onboarding::FoundState {
            installs: Vec::new(),
            selected: 0,
        });
    assert!(!app.has_active_animation());
    app.pictures.assume_loading("tukui-elvui");
    assert!(app.has_active_animation());
}

#[test]
fn old_pictures_are_cleared_before_anything_loads() {
    let temp = tempdir().expect("tempdir");
    let mut app = app();
    app.pictures = crate::app::pictures::Pictures::new(temp.path());
    let store = app.pictures.store().clone();
    store.write_picture("wago-old", b"png").expect("write");
    let old = store.dir().join("wago-old.img");
    std::fs::File::options()
        .write(true)
        .open(&old)
        .expect("open")
        .set_modified(
            std::time::SystemTime::now()
                - lemonup_core::pictures::PRUNE_AFTER
                - std::time::Duration::from_secs(60),
        )
        .expect("set time");
    // Done by the time it returns: no load can write a picture it would then remove.
    app.prune_pictures();
    assert!(!old.exists());
}

#[test]
fn full_screen_details_shows_the_addons_picture_over_the_lists_pictures() {
    let mut app = app();
    // Every addon has a picture, so the list's rows hold their places under the sheet.
    for item in &mut app.dashboard.items {
        let slug = item.folder.to_lowercase();
        item.source = lemonup_core::SourceKind::Wago;
        item.source_url = Some(format!("https://addons.wago.io/addons/{slug}"));
        app.pictures.assume_ready(&PictureId::Wago(slug));
    }
    let index = (app.dashboard.rows.iter())
        .position(|row| row.folder == "First")
        .expect("row");
    app.dashboard.list_state.select(Some(index));
    app.apply(AppAction::SetInspectOverlay(true));
    // Under 120 columns Details takes the whole screen, its picture where the list's were.
    for (width, height) in [(80, 24), (113, 30)] {
        let text = frame_text(&mut app, width, height);
        assert_eq!(
            text.matches("\u{1b}_Gq=2,i=").count(),
            1,
            "{width}x{height}: {text:?}"
        );
        // Not the list's initials, dimmed in a stack where the picture goes.
        let rows = render_rows(&mut app, width, height);
        assert!(
            !rows
                .iter()
                .any(|row| ["Fi", "Se", "Th"].contains(&row.trim())),
            "{width}x{height}:\n{}",
            rows.join("\n")
        );
    }
}
