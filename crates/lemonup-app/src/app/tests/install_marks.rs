//! Marking several Install results and installing them one at a time. The
//! installs never run: each test answers for them with the event the
//! install task sends.

use super::*;
use crate::app::direct_install::DirectInstallOutcome;

const ADDONS: &str = "C:\\Sandbox\\World of Warcraft\\_retail_\\Interface\\AddOns";

fn result(id: &str, name: &str) -> WagoSearchResult {
    WagoSearchResult {
        id: id.to_string(),
        display_name: name.to_string(),
        summary: None,
        owner: Some("Owner".to_string()),
        authors: Vec::new(),
        website_url: None,
        download_count: Some(1_000),
        version: Some("1.0.0".to_string()),
    }
}

/// Install after a search for `query` found `results` and the matching
/// known addons, the cursor on the first row.
fn search(app: &mut App, query: &str, results: Vec<WagoSearchResult>) {
    app.search_pane.query = query.into();
    app.search_pane.in_progress = true;
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoSearchFinished(Ok(WagoSearchOutcome {
            query: query.to_string(),
            results,
        }))),
    );
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.selected_result = Some(0);
}

fn install_app() -> App {
    let mut app = app_for_tests(ShellMode::Dashboard);
    app.effective_addon_dir = Some(PathBuf::from(ADDONS));
    app.known_addons = test_known_addons();
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    app
}

fn press(app: &mut App, code: KeyCode) {
    for message in app.messages_for_key(KeyEvent::new(code, KeyModifiers::NONE)) {
        apply_all(app, message);
    }
}

/// Moves the cursor to the row named `name`, and marks it with space.
fn mark(app: &mut App, name: &str) {
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.selected_result = app
        .search_pane
        .results
        .iter()
        .position(|result| result.display_name == name);
    assert!(app.search_pane.selected_result.is_some(), "{name}");
    press(app, KeyCode::Char(' '));
}

fn marked_names(app: &App) -> Vec<String> {
    app.search_pane
        .marks
        .items()
        .iter()
        .map(|addon| addon.name().to_string())
        .collect()
}

/// One pass of the run: applies what it does, except starting an install,
/// which it returns.
fn pump(app: &mut App) -> Option<AppAction> {
    let mut started = None;
    for action in app.install_batch_actions() {
        match action {
            AppAction::StartWagoInstall { .. } | AppAction::StartDirectInstall { .. } => {
                started = Some(action);
            }
            action => app.apply(action),
        }
    }
    started
}

fn scan() -> AddonScanOutcome {
    AddonScanOutcome {
        path: PathBuf::from(ADDONS),
        summary: ScanSummary::default(),
        addons: Vec::new(),
        drift_report: DriftReport::empty(),
    }
}

fn wago_installed(app: &mut App, id: &str, name: &str) {
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
            WagoInstallTaskOutcome::Installed(WagoInstallOutcome {
                summary: WagoInstallSummary {
                    addon_id: id.to_string(),
                    addon_name: name.to_string(),
                    parent_folder: name.to_string(),
                    installed_folders: vec![name.to_string()],
                    stability: crate::wago::WagoStability::Stable,
                    version: Some("1.0.0".to_string()),
                    dry_run: false,
                },
                sync: scan(),
            }),
        ))),
    );
}

fn wago_failed(app: &mut App, kind: SourceErrorKind) {
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Err(SourceError::new(
            kind, "test",
        )))),
    );
}

fn started_wago_target(action: Option<AppAction>) -> String {
    match action {
        Some(AppAction::StartWagoInstall {
            request,
            replace_folders,
            ..
        }) => {
            assert_eq!(replace_folders, None);
            request.target
        }
        other => panic!("expected a Wago.io install, got {other:?}"),
    }
}

fn screen(app: &mut App) -> String {
    render_rows(app, 80, 24).join("\n")
}

/// The run's row for the addon named `name`.
fn run_row(text: &str, name: &str) -> String {
    text.lines()
        .find(|line| line.contains(&format!(" {name}  ")))
        .unwrap_or_else(|| panic!("no row for {name}:\n{text}"))
        .to_string()
}

fn key_line(app: &mut App) -> String {
    render_rows(app, 80, 24).last().cloned().unwrap_or_default()
}

#[test]
fn space_marks_a_result_and_the_mark_stays_through_a_new_search() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    assert_eq!(marked_names(&app), ["Bagnon"]);
    let rows = render_rows(&mut app, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains("▌● Bagnon")),
        "{rows:#?}"
    );
    let keys = rows.last().cloned().unwrap_or_default();
    assert!(keys.contains("1 selected:"), "{keys}");
    assert!(keys.contains("space unselect"), "{keys}");
    assert!(keys.contains("esc clear"), "{keys}");

    // Typing a new search keeps the mark, and the row shows it again when it comes back.
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.search_pane.focus, SearchFocus::Box);
    search(&mut app, "details", vec![result("details", "Details!")]);
    mark(&mut app, "Details!");
    assert_eq!(marked_names(&app), ["Bagnon", "Details!"]);
    search(
        &mut app,
        "bags",
        vec![result("adi", "AdiBags"), result("bagnon", "Bagnon")],
    );
    let rows = render_rows(&mut app, 80, 24);
    assert!(
        rows.iter().any(|row| row.contains(" ● Bagnon")),
        "{rows:#?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("▌  AdiBags")),
        "{rows:#?}"
    );

    // Space again unmarks it.
    mark(&mut app, "Bagnon");
    assert_eq!(marked_names(&app), ["Details!"]);
}

#[test]
fn space_types_in_the_box_and_esc_clears_the_marks_before_closing() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    app.search_pane.focus = SearchFocus::Box;
    press(&mut app, KeyCode::Char(' '));
    assert!(app.search_pane.query.value().contains(' '));
    assert_eq!(marked_names(&app), ["Bagnon"]);

    press(&mut app, KeyCode::Esc);
    assert!(app.search_pane.marks.is_empty());
    assert_eq!(app.dashboard.detail_mode, DetailMode::Search);
    press(&mut app, KeyCode::Esc);
    assert_ne!(app.dashboard.detail_mode, DetailMode::Search);
}

#[test]
fn rows_enter_cannot_install_or_linked_known_ones_cannot_be_marked() {
    let mut app = install_app();
    let mut raid = AddonRecord::new("Known Raid Tools", "KnownRaidTools", SourceKind::GitHub);
    raid.source_url = Some("https://github.com/RaidOwner/KnownRaidTools".to_string());
    app.dashboard = DashboardState::from_addons(vec![raid]);
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);

    for name in ["Known Bags", "Known Raid Tools"] {
        mark(&mut app, name);
        assert!(app.search_pane.marks.is_empty(), "{name}");
        assert!(!key_line(&mut app).contains("space"), "{name}");
    }
    // Enter doesn't reinstall a linked known addon, so it can't be selected.
    assert!(
        app.status_line
            .text
            .contains("Known Raid Tools is already in your addon list."),
        "{:?}",
        app.status_line
    );
    assert!(
        !app.status_line.text.contains("Enter"),
        "{:?}",
        app.status_line
    );
    mark(&mut app, "Known Bags");
    assert!(
        app.status_line.text.contains("Only on CurseForge."),
        "{:?}",
        app.status_line
    );
    mark(&mut app, "Bagnon");
    assert_eq!(marked_names(&app), ["Bagnon"]);
}

/// The preview under the results, one line per row, unwrapped.
fn preview_text(app: &App) -> String {
    app.search_selected_preview_lines(200)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Install with Bagnon already in the addon list, linked to it on Wago.io,
/// after a search that found it and AdiBags.
fn install_app_with_bagnon_linked() -> App {
    install_app_with_bagnon_linked_and(Vec::new())
}

/// `install_app_with_bagnon_linked`, with `others` in the addon list too.
fn install_app_with_bagnon_linked_and(others: Vec<AddonRecord>) -> App {
    let mut app = install_app();
    let mut linked = AddonRecord::new("Bagnon", "Bagnon", SourceKind::Wago);
    linked.source_url = Some("https://addons.wago.io/addons/bagnon".to_string());
    app.dashboard = DashboardState::from_addons([vec![linked], others].concat());
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    let mut bagnon = result("bagnon", "Bagnon");
    bagnon.website_url = Some("https://addons.wago.io/addons/bagnon".to_string());
    search(&mut app, "bags", vec![bagnon, result("adi", "AdiBags")]);
    app
}

#[test]
fn an_addon_you_already_have_can_be_selected_and_says_it_reinstalls() {
    let mut app = install_app_with_bagnon_linked();
    let wide = |app: &mut App| preview_text(app);
    let on_bagnon = |app: &mut App| {
        app.search_pane.selected_result = app
            .search_pane
            .results
            .iter()
            .position(|result| result.display_name == "Bagnon");
    };
    // Alone, enter reinstalls it.
    on_bagnon(&mut app);
    let text = wide(&mut app);
    assert!(
        text.contains("You already have this one. Enter reinstalls it over your copy."),
        "{text}"
    );

    // With another addon selected, enter installs that, so the preview says
    // what selecting it would do.
    mark(&mut app, "AdiBags");
    on_bagnon(&mut app);
    let text = wide(&mut app);
    assert!(
        text.contains("You already have this one. If you select it, it reinstalls over your copy."),
        "{text}"
    );
    mark(&mut app, "Bagnon");
    assert_eq!(marked_names(&app), ["AdiBags", "Bagnon"]);

    // The rail says which one reinstalls.
    let rows = render_rows(&mut app, 140, 30);
    assert!(
        rows.iter().any(|row| row.contains("● Bagnon (reinstall)")),
        "{rows:#?}"
    );
    let adi = rows
        .iter()
        .find(|row| row.contains("● AdiBags"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(!adi.contains("reinstall"), "{adi}");

    // So does the line on a narrow sheet.
    let text = screen(&mut app);
    assert!(
        text.contains("Selected (2): AdiBags, Bagnon (reinstall)"),
        "{text}"
    );

    // Selected, the preview says so.
    on_bagnon(&mut app);
    let text = wide(&mut app);
    assert!(
        text.contains("You already have this one. Selected, it reinstalls over your copy."),
        "{text}"
    );
    assert!(!text.contains("Enter reinstalls"), "{text}");
}

#[test]
fn with_addons_selected_the_preview_of_a_copy_that_isnt_linked_doesnt_offer_enter() {
    let mut app = install_app();
    app.dashboard = DashboardState::from_addons(vec![
        AddonRecord::new("AdiBags", "AdiBags", SourceKind::Manual),
        AddonRecord::new("Known Raid Tools", "KnownRaidTools", SourceKind::Manual),
    ]);
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    search(
        &mut app,
        "known",
        vec![result("adi", "AdiBags"), result("bagnon", "Bagnon")],
    );
    let preview_of = |app: &mut App, name: &str| {
        app.search_pane.selected_result = app
            .search_pane
            .results
            .iter()
            .position(|result| result.display_name == name);
        preview_text(app)
    };
    for name in ["AdiBags", "Known Raid Tools"] {
        let text = preview_of(&mut app, name);
        assert!(
            text.contains("You have a copy that isn't linked. Enter replaces it with this one."),
            "{name}: {text}"
        );
    }
    mark(&mut app, "Bagnon");
    for name in ["AdiBags", "Known Raid Tools"] {
        let text = preview_of(&mut app, name);
        assert!(
            text.contains(
                "You have a copy that isn't linked. If you select it, this one replaces it."
            ),
            "{name}: {text}"
        );
        assert!(!text.contains("Enter replaces"), "{name}: {text}");
        mark(&mut app, name);
        let text = preview_of(&mut app, name);
        assert!(
            text.contains("You have a copy that isn't linked. Selected, this one replaces it."),
            "{name}: {text}"
        );
    }
}

#[test]
fn a_long_name_on_the_selected_line_keeps_its_reinstall_label() {
    let long = "Bagnon With A Very Long Name That Does Not Fit";
    for simple in [false, true] {
        let mut app = install_app();
        if simple {
            app.ui_theme.symbols = crate::theme::Symbols::SIMPLE;
        }
        let mut linked = AddonRecord::new(long, "Bagnon", SourceKind::Wago);
        linked.source_url = Some("https://addons.wago.io/addons/bagnon".to_string());
        app.dashboard = DashboardState::from_addons(vec![linked]);
        app.apply(AppAction::SetDetailMode(DetailMode::Search));
        let mut bagnon = result("bagnon", long);
        bagnon.website_url = Some("https://addons.wago.io/addons/bagnon".to_string());
        search(
            &mut app,
            "bags",
            vec![bagnon, result("adi", "AdiBags"), result("dbm", "DBM")],
        );
        mark(&mut app, long);
        mark(&mut app, "AdiBags");
        mark(&mut app, "DBM");
        let text = screen(&mut app);
        let line = text
            .lines()
            .find(|line| line.contains("Selected (3): "))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(line.contains(" (reinstall) +2 more"), "{line}");
        // The rail keeps it too.
        let rows = render_rows(&mut app, 140, 30);
        assert!(
            rows.iter().any(|row| row.contains(" (reinstall)")),
            "{rows:#?}"
        );
    }
}

#[test]
fn no_to_a_reinstall_in_a_run_keeps_your_copy_and_a_replaced_copy_says_installing() {
    let mut app = install_app_with_bagnon_linked_and(vec![AddonRecord::new(
        "AdiBags",
        "AdiBags",
        SourceKind::Manual,
    )]);
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    let ask = |app: &mut App, id: &str, name: &str, tracked: bool| {
        let request = PendingWagoInstallRequest {
            target: started_wago_target(pump(app)),
            source: WagoInstallSource::SearchResult,
        };
        assert_eq!(request.target, id);
        apply_all(
            app,
            AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
                WagoInstallTaskOutcome::NeedsConfirmation {
                    request,
                    inspection: WagoInstallInspection {
                        addon_id: id.to_string(),
                        addon_name: name.to_string(),
                        parent_folder: name.to_string(),
                        installed_folders: vec![name.to_string()],
                        stability: crate::wago::WagoStability::Stable,
                        version: None,
                        existing_folders: vec![name.to_string()],
                        tracked_parent: tracked.then(|| name.to_string()),
                    },
                },
            ))),
        );
        app.note_question_shown(Instant::now());
    };

    // No to the reinstall keeps your copy, and the run goes on.
    ask(&mut app, "bagnon", "Bagnon", true);
    press(&mut app, KeyCode::Char('n'));
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Bagnon").contains("Kept your copy"),
        "{text}"
    );

    // Yes to replacing a copy that isn't linked is an install, not a reinstall.
    ask(&mut app, "adi", "AdiBags", false);
    let mut started = false;
    for message in app.messages_for_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)) {
        for action in app.update(message) {
            match action {
                AppAction::StartWagoInstall { .. } => started = true,
                action => app.apply(action),
            }
        }
    }
    assert!(started);
    assert!(
        app.status_line
            .text
            .contains("Installing AdiBags from Wago.io"),
        "{:?}",
        app.status_line
    );
    let text = screen(&mut app);
    let adi = run_row(&text, "AdiBags");
    assert!(
        adi.contains("Installing") && !adi.contains("Reinstall"),
        "{adi}"
    );

    wago_installed(&mut app, "adi", "AdiBags");
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("✓ Installed 1 of 2."), "{text}");
    assert!(
        run_row(&text, "Bagnon").contains("Kept your copy"),
        "{text}"
    );
}

#[test]
fn a_run_asks_before_it_reinstalls_an_addon_you_have_and_labels_its_row() {
    let mut app = install_app_with_bagnon_linked();
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);

    // Before it starts, the row already says it reinstalls.
    let text = screen(&mut app);
    assert!(run_row(&text, "Bagnon").contains("Reinstall"), "{text}");
    assert!(!run_row(&text, "AdiBags").contains("Reinstall"), "{text}");

    let request = PendingWagoInstallRequest {
        target: started_wago_target(pump(&mut app)),
        source: WagoInstallSource::SearchResult,
    };
    assert_eq!(request.target, "bagnon");
    assert!(
        app.status_line
            .text
            .contains("Reinstalling Bagnon from Wago.io"),
        "{:?}",
        app.status_line
    );
    let text = screen(&mut app);
    assert!(run_row(&text, "Bagnon").contains("Reinstalling"), "{text}");

    // It still asks, as enter on it alone does.
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
            WagoInstallTaskOutcome::NeedsConfirmation {
                request,
                inspection: WagoInstallInspection {
                    addon_id: "bagnon".to_string(),
                    addon_name: "Bagnon".to_string(),
                    parent_folder: "Bagnon".to_string(),
                    installed_folders: vec!["Bagnon".to_string()],
                    stability: crate::wago::WagoStability::Stable,
                    version: None,
                    existing_folders: vec!["Bagnon".to_string()],
                    tracked_parent: Some("Bagnon".to_string()),
                },
            },
        ))),
    );
    assert!(app.pending_wago_install_confirmation.is_some());
    assert_eq!(pump(&mut app), None);
    app.note_question_shown(Instant::now());

    // Yes reinstalls it over the folders the question named.
    let mut started = None;
    for message in app.messages_for_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)) {
        for action in app.update(message) {
            match action {
                AppAction::StartWagoInstall { .. } => started = Some(action),
                action => app.apply(action),
            }
        }
    }
    assert!(
        matches!(
            &started,
            Some(AppAction::StartWagoInstall { replace_folders: Some(folders), .. })
                if folders == &["Bagnon".to_string()]
        ),
        "{started:?}"
    );
    assert!(
        app.status_line
            .text
            .contains("Reinstalling Bagnon from Wago.io"),
        "{:?}",
        app.status_line
    );
    wago_installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(started_wago_target(pump(&mut app)), "adi");
    wago_installed(&mut app, "adi", "AdiBags");
    pump(&mut app);

    // The summary keeps the label.
    let text = screen(&mut app);
    assert!(text.contains("✓ Installed 2 addons."), "{text}");
    assert!(run_row(&text, "Bagnon").contains("Reinstalled"), "{text}");
    let adi = run_row(&text, "AdiBags");
    assert!(
        adi.contains("Installed") && !adi.contains("Reinstalled"),
        "{adi}"
    );
}

#[test]
fn the_selected_line_shows_every_name_that_fits() {
    let mut app = install_app();
    // 80 columns leave 58 for the names: these take 56, the last name short.
    let names = [
        "Abcdefghijklmnopq",
        "Abcdefghijklmnopr",
        "Abcdefghijklmn",
        "DBM",
    ];
    search(
        &mut app,
        "x",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    for name in names {
        mark(&mut app, name);
    }
    let rows = render_rows(&mut app, 80, 24);
    let line = rows
        .iter()
        .find(|row| row.contains("Selected (4): "))
        .expect("the selected line");
    assert!(line.contains(&names.join(", ")), "{line}");
    assert!(!line.contains("more"), "{line}");
}

#[test]
fn the_rail_shows_names_up_to_its_edge() {
    let mut app = install_app();
    let name = "Abcdefghijklmnopqrstuvw";
    search(&mut app, "x", vec![result("long", name)]);
    mark(&mut app, name);
    let rows = render_rows(&mut app, 140, 30);
    assert!(
        rows.iter().any(|row| row.contains(&format!("● {name}"))),
        "{rows:#?}"
    );
}

#[test]
fn enter_installs_the_marked_addons_one_at_a_time_and_says_how_it_went() {
    let mut app = install_app();
    search(
        &mut app,
        "known",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.batch.is_some());

    // Bagnon first, from Wago.io.
    assert_eq!(started_wago_target(pump(&mut app)), "bagnon");
    assert!(app.wago_install_in_progress);
    let keys = key_line(&mut app);
    assert!(keys.contains("Installing 1 of 3."), "{keys}");
    assert!(keys.contains("esc stop after this one"), "{keys}");
    let text = screen(&mut app);
    assert!(text.contains("Installing 1 of 3"), "{text}");
    assert!(
        run_row(&text, "Bagnon").contains("Wago.io  Installing"),
        "{text}"
    );
    assert!(run_row(&text, "AdiBags").contains('○'), "{text}");
    // One at a time: nothing else starts while it runs, and other keys do nothing.
    assert_eq!(pump(&mut app), None);
    assert!(
        app.messages_for_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    wago_installed(&mut app, "bagnon", "Bagnon");

    // The known addon installs from GitHub without asking first.
    match pump(&mut app) {
        Some(AppAction::StartDirectInstall {
            request,
            replace_folders,
            ..
        }) => {
            let expected = crate::app::direct_install::known_direct_request(&app.known_addons[0]);
            assert_eq!(Some(request), expected);
            assert!(replace_folders.is_empty());
        }
        other => panic!("expected a GitHub install, got {other:?}"),
    }
    assert!(app.search_pane.pending_direct_install().is_none());
    let text = screen(&mut app);
    assert!(text.contains("Installing 2 of 3"), "{text}");
    assert!(run_row(&text, "Bagnon").contains("Installed"), "{text}");
    assert!(
        run_row(&text, "Known Raid Tools").contains("GitHub   Installing"),
        "{text}"
    );
    let request =
        crate::app::direct_install::known_direct_request(&app.known_addons[0]).expect("request");
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::DirectInstallFinished {
            request,
            result: Ok(DirectInstallOutcome {
                addon_name: "KnownRaidTools".to_string(),
                parent_folder: "KnownRaidTools".to_string(),
                warning: None,
                sync: scan(),
            }),
        }),
    );

    // AdiBags fails on its own: the run goes on to the end.
    assert_eq!(started_wago_target(pump(&mut app)), "adi");
    wago_failed(&mut app, SourceErrorKind::NotFound);
    assert!(!app.wago_install_in_progress);
    assert_eq!(pump(&mut app), None);

    assert!(app.search_pane.batch.is_none());
    let text = screen(&mut app);
    assert!(text.contains("! Installed 2 of 3."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("✗ AdiBags"), "{text}");
    assert!(
        run_row(&text, "AdiBags").contains("Wago.io doesn't have that addon."),
        "{text}"
    );
    // What failed stays marked, and enter tries it again.
    assert_eq!(marked_names(&app), ["AdiBags"]);
    let keys = key_line(&mut app);
    assert!(keys.contains("enter try again"), "{keys}");
    assert!(keys.contains("esc back to my addons"), "{keys}");
    press(&mut app, KeyCode::Enter);
    assert_eq!(started_wago_target(pump(&mut app)), "adi");
}

#[test]
fn a_failure_every_addon_would_hit_stops_the_run() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![
            result("bagnon", "Bagnon"),
            result("adi", "AdiBags"),
            result("arken", "ArkInventory"),
        ],
    );
    for name in ["Bagnon", "AdiBags", "ArkInventory"] {
        mark(&mut app, name);
    }
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    wago_failed(&mut app, SourceErrorKind::NoConnection);
    assert_eq!(pump(&mut app), None);
    let text = screen(&mut app);
    assert!(text.contains("! Installed none of the 3 addons."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert!(
        run_row(&text, "ArkInventory").contains("Not tried"),
        "{text}"
    );
    assert_eq!(marked_names(&app), ["Bagnon", "AdiBags", "ArkInventory"]);
}

#[test]
fn esc_during_the_run_stops_it_after_the_addon_installing_now() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    press(&mut app, KeyCode::Esc);
    // The sheet stays open and says so.
    assert_eq!(app.dashboard.detail_mode, DetailMode::Search);
    assert!(screen(&mut app).contains("Stopping after Bagnon."));
    assert!(key_line(&mut app).contains("Stopping after this one."));
    wago_installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(pump(&mut app), None);
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert!(key_line(&mut app).contains("enter install the rest"));
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn no_to_replacing_a_not_linked_copy_skips_it_and_the_run_goes_on() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    let request = PendingWagoInstallRequest {
        target: started_wago_target(pump(&mut app)),
        source: WagoInstallSource::SearchResult,
    };
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
            WagoInstallTaskOutcome::NeedsConfirmation {
                request,
                inspection: WagoInstallInspection {
                    addon_id: "bagnon".to_string(),
                    addon_name: "Bagnon".to_string(),
                    parent_folder: "Bagnon".to_string(),
                    installed_folders: vec!["Bagnon".to_string()],
                    stability: crate::wago::WagoStability::Stable,
                    version: None,
                    existing_folders: vec!["Bagnon".to_string()],
                    tracked_parent: None,
                },
            },
        ))),
    );
    // The question waits for an answer: nothing else starts.
    assert!(app.pending_wago_install_confirmation.is_some());
    assert_eq!(pump(&mut app), None);
    app.note_question_shown(Instant::now());
    press(&mut app, KeyCode::Char('n'));
    assert!(app.pending_wago_install_confirmation.is_none());

    assert_eq!(started_wago_target(pump(&mut app)), "adi");
    wago_installed(&mut app, "adi", "AdiBags");
    pump(&mut app);
    let text = screen(&mut app);
    // Keeping your copy is no problem: the sheet agrees with the status bar.
    assert!(text.contains("✓ Installed 1 of 2."), "{text}");
    assert_eq!(app.status_line.kind, StatusKind::Done);
    assert!(
        run_row(&text, "Bagnon").contains("Kept your copy"),
        "{text}"
    );
    assert!(app.search_pane.marks.is_empty());
    assert!(key_line(&mut app).contains("enter install another"));
}

#[test]
fn a_run_where_all_install_says_so_in_green_words() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    // With the box empty, enter installs the marked addons too.
    app.search_pane.focus = SearchFocus::Box;
    app.search_pane.query = TextInput::default();
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("✓ Installed 1 addon."), "{text}");
    assert!(text.contains("It's in your addon list now."), "{text}");
    assert!(app.search_pane.marks.is_empty());
}

fn summary(id: &str, name: &str) -> WagoInstallSummary {
    WagoInstallSummary {
        addon_id: id.to_string(),
        addon_name: name.to_string(),
        parent_folder: name.to_string(),
        installed_folders: vec![name.to_string()],
        stability: crate::wago::WagoStability::Stable,
        version: Some("1.0.0".to_string()),
        dry_run: false,
    }
}

#[test]
fn a_known_addons_folders_in_the_way_still_ask_and_name_them() {
    let mut app = install_app();
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "Bagnon");
    press(&mut app, KeyCode::Enter);
    let Some(AppAction::StartDirectInstall { request, .. }) = pump(&mut app) else {
        panic!("expected a GitHub install");
    };
    let clash = FolderClash {
        replaceable: vec!["KnownRaidTools".to_string()],
        ..FolderClash::default()
    };
    let mut error = SourceError::new(SourceErrorKind::FoldersInTheWay, "in the way");
    error.clash = Some(Box::new(clash));
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::DirectInstallFinished {
            request: request.clone(),
            result: Err(error),
        }),
    );
    // The question waits: nothing else starts.
    let (_, _, folders, _) = app.search_pane.pending_direct_replace().expect("question");
    assert_eq!(folders, ["KnownRaidTools"]);
    assert_eq!(pump(&mut app), None);
    // The list stays under the question, and the row says it waits on you.
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(text.contains("Needs your answer"), "{text}");
    assert!(text.contains("Bagnon"), "{text}");
    app.note_question_shown(Instant::now());

    // Yes replaces exactly the folders the question named.
    let yes = app.messages_for_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(yes, vec![AppMessage::SearchConfirmReplace]);
    let actions = app.update(AppMessage::SearchConfirmReplace);
    assert!(actions.iter().any(|action| matches!(
        action,
        AppAction::StartDirectInstall { replace_folders, .. }
            if replace_folders == &["KnownRaidTools".to_string()]
    )));

    // No skips it, and Bagnon still installs.
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(started_wago_target(pump(&mut app)), "bagnon");
    wago_installed(&mut app, "bagnon", "Bagnon");
    pump(&mut app);
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Known Raid Tools").contains("Kept your copy"),
        "{text}"
    );
}

#[test]
fn an_install_the_list_was_not_read_after_stops_the_run() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
            WagoInstallTaskOutcome::InstalledNotRefreshed {
                summary: summary("bagnon", "Bagnon"),
                reason: "database is locked".to_string(),
            },
        ))),
    );
    assert_eq!(pump(&mut app), None);
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert!(run_row(&text, "Bagnon").contains('✓'), "{text}");
    // The list wasn't read again, so the screen doesn't say it shows Bagnon.
    assert!(!text.contains("in your addon list now"), "{text}");
    assert!(text.contains("Reload the game interface"), "{text}");
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn the_curseforge_note_of_an_addon_in_a_run_shows_in_the_summary() {
    let mut app = install_app();
    let _game = use_curseforge(&mut app, &["Bagnon"]);
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    pump(&mut app);
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Bagnon").contains("CurseForge also manages it."),
        "{text}"
    );
}

#[test]
fn after_a_link_installs_with_addons_selected_enter_says_it_installs_them() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    // A link installed on its own: the box and the results empty.
    app.search_pane = app.search_pane.finished(SearchInstallState::Success {
        addon_id: "https://github.com/a/b".to_string(),
        addon_name: "B".to_string(),
        parent_folder: "B".to_string(),
        warning: None,
    });
    let keys = key_line(&mut app);
    assert!(keys.contains("enter install the selected one"), "{keys}");
    assert!(screen(&mut app).contains("install the selected one"));
    assert_eq!(
        app.messages_for_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        vec![AppMessage::SearchInstallSelected]
    );
    // Esc goes back to the list, as the screen says.
    assert_eq!(
        app.messages_for_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        vec![AppMessage::DashboardCloseOverlay]
    );
}

#[test]
fn space_on_a_row_that_cannot_be_selected_says_why_and_stays_in_the_results() {
    let mut app = install_app();
    search(&mut app, "known", vec![]);
    mark(&mut app, "Known Bags");
    assert!(app.search_pane.marks.is_empty());
    assert_eq!(app.search_pane.focus, SearchFocus::Results);
    assert!(!app.search_pane.query.value().contains(' '));
    assert_eq!(app.status_line.kind, StatusKind::Note);
    assert!(
        app.status_line.text.contains("Only on CurseForge"),
        "{:?}",
        app.status_line
    );
}

fn github_failed(app: &mut App, kind: SourceErrorKind) {
    let request =
        crate::app::direct_install::known_direct_request(&app.known_addons[0]).expect("request");
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::DirectInstallFinished {
            request,
            result: Err(SourceError::new(kind, "test")),
        }),
    );
}

#[test]
fn a_source_asking_to_slow_down_stops_only_its_own_addons() {
    let mut app = install_app();
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "Bagnon");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    github_failed(&mut app, SourceErrorKind::SlowDown);
    // GitHub's rate limit doesn't keep Bagnon from Wago.io.
    assert_eq!(started_wago_target(pump(&mut app)), "bagnon");
    wago_installed(&mut app, "bagnon", "Bagnon");
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");

    // Wago.io refusing the key leaves the other Wago.io addons untried.
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    wago_failed(&mut app, SourceErrorKind::KeyRejected);
    assert_eq!(pump(&mut app), None);
    let text = screen(&mut app);
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    // The key box doesn't open in the middle of the summary.
    assert!(app.search_pane.key_box.is_none());
}

#[test]
fn addons_that_failed_the_same_way_share_a_line() {
    let mut app = install_app();
    let names = ["Aa", "Bb", "Cc"];
    search(
        &mut app,
        "x",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    for name in names {
        mark(&mut app, name);
    }
    press(&mut app, KeyCode::Enter);
    for _ in names {
        pump(&mut app);
        wago_failed(&mut app, SourceErrorKind::NotFound);
    }
    pump(&mut app);
    let text = screen(&mut app);
    for name in ["Aa", "Bb", "Cc"] {
        assert!(run_row(&text, name).contains("✗ "), "{text}");
        assert!(run_row(&text, name).contains("Didn't install"), "{text}");
    }
    // The advice they share is said once, under the list.
    assert_eq!(
        text.matches("Wago.io doesn't have that addon.").count(),
        1,
        "{text}"
    );
}

#[test]
fn saying_no_to_every_replace_only_keeps_your_copies() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    press(&mut app, KeyCode::Enter);
    let request = PendingWagoInstallRequest {
        target: started_wago_target(pump(&mut app)),
        source: WagoInstallSource::SearchResult,
    };
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
            WagoInstallTaskOutcome::NeedsConfirmation {
                request,
                inspection: WagoInstallInspection {
                    addon_id: "bagnon".to_string(),
                    addon_name: "Bagnon".to_string(),
                    parent_folder: "Bagnon".to_string(),
                    installed_folders: vec!["Bagnon".to_string()],
                    stability: crate::wago::WagoStability::Stable,
                    version: None,
                    existing_folders: vec!["Bagnon".to_string()],
                    tracked_parent: None,
                },
            },
        ))),
    );
    app.note_question_shown(Instant::now());
    press(&mut app, KeyCode::Char('n'));
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("Kept your copy."), "{text}");
    assert!(!text.contains("! "), "{text}");
    // Nothing went wrong, so the status bar doesn't call it a problem or a win.
    assert_eq!(app.status_line.kind, StatusKind::Note);
    assert!(
        app.status_line.text.contains("Kept your copy"),
        "{:?}",
        app.status_line
    );
}

#[test]
fn the_count_moves_past_addons_left_untried() {
    let mut app = install_app();
    search(
        &mut app,
        "known",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    mark(&mut app, "Known Raid Tools");
    press(&mut app, KeyCode::Enter);
    assert_eq!(started_wago_target(pump(&mut app)), "bagnon");
    // Wago.io refusing the key leaves AdiBags untried, so the known addon is
    // the third and last.
    wago_failed(&mut app, SourceErrorKind::KeyRejected);
    assert!(matches!(
        pump(&mut app),
        Some(AppAction::StartDirectInstall { .. })
    ));
    let batch = app.search_pane.batch.as_ref().expect("run");
    assert_eq!((batch.position(), batch.total()), (3, 3));
}

#[test]
fn enter_waits_while_the_curseforge_question_is_open() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    app.curseforge_mark = Some(crate::app::CurseForgeMark {
        names: vec!["Bagnon".to_string()],
        folders: vec!["Bagnon".to_string()],
    });
    let actions = app.update(AppMessage::SearchInstallSelected);
    assert!(app.search_pane.batch.is_none());
    assert!(
        actions
            .iter()
            .all(|action| !matches!(action, AppAction::SetSearchPaneState(_))),
        "{actions:?}"
    );
}

#[test]
fn installing_a_selected_addon_on_its_own_unselects_it() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    app.search_pane = app.search_pane.finish_install(&summary("bagnon", "Bagnon"));
    assert_eq!(marked_names(&app), ["AdiBags"]);

    let mut app = install_app();
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "Bagnon");
    let request =
        crate::app::direct_install::known_direct_request(&app.known_addons[0]).expect("request");
    app.search_pane = app.search_pane.finish_direct_install(
        &request,
        &DirectInstallOutcome {
            addon_name: "Known Raid Tools".to_string(),
            parent_folder: "KnownRaidTools".to_string(),
            warning: None,
            sync: scan(),
        },
    );
    assert_eq!(marked_names(&app), ["Bagnon"]);
}

#[test]
fn after_a_failed_install_enter_tries_that_addon_again_even_with_addons_selected() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "AdiBags");
    app.search_pane.selected_result = Some(0);
    let checking = app
        .search_pane
        .start_install_check(&result("bagnon", "Bagnon"));
    app.search_pane = checking.fail_install(
        Some("bagnon".to_string()),
        Some("Bagnon".to_string()),
        "Wago.io",
        &SourceError::new(SourceErrorKind::NotFound, "test"),
    );
    let actions = app.update(AppMessage::SearchInstallSelected);
    assert!(app.search_pane.batch.is_none());
    assert!(actions.iter().any(|action| matches!(
        action,
        AppAction::StartWagoInstall { request, .. } if request.target == "bagnon"
    )));
    // Space types, as every letter does on the failure.
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn help_from_the_box_lists_space_for_the_results() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    app.search_pane.focus = SearchFocus::Box;
    assert!(app.help_row_applies(crate::app::keymap::HelpWhen::MarkableResult));
}

#[test]
fn the_selected_addons_stay_in_sight_while_you_search_again() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    assert!(!screen(&mut app).contains("Selected ("));
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    // Typing the next search: the rows marked earlier aren't on screen, their names are.
    press(&mut app, KeyCode::Char('x'));
    search(&mut app, "details", vec![result("details", "Details!")]);
    app.search_pane.focus = SearchFocus::Box;
    let text = screen(&mut app);
    assert!(text.contains("● Selected (2): Bagnon, AdiBags"), "{text}");

    // A wide window lists them one per row on the right instead.
    let rows = render_rows(&mut app, 140, 30);
    let at = |name: &str| {
        rows.iter()
            .position(|row| row.contains(&format!("● {name}")))
            .unwrap_or_else(|| panic!("{name}: {rows:#?}"))
    };
    assert!(
        rows.iter().any(|row| row.contains("│ Selected (2)")),
        "{rows:#?}"
    );
    assert_eq!(at("AdiBags"), at("Bagnon") + 1);
    assert!(!rows.iter().any(|row| row.contains("Selected (2): ")));

    // While they install, the run's own line takes over.
    app.search_pane.focus = SearchFocus::Results;
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.batch.is_some());
    assert!(!screen(&mut app).contains("Selected ("));
    assert!(
        !render_rows(&mut app, 140, 30)
            .join("\n")
            .contains("Selected (")
    );
}

#[test]
fn many_selected_addons_end_in_a_count_of_the_rest() {
    let mut app = install_app();
    let names: Vec<String> = (1..=40).map(|n| format!("Long Addon Name {n}")).collect();
    search(
        &mut app,
        "long",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    for name in &names {
        mark(&mut app, name);
    }
    let rows = render_rows(&mut app, 80, 24);
    let line = rows
        .iter()
        .find(|row| row.contains("Selected (40): "))
        .expect("the selected line");
    assert!(line.contains("Long Addon Name 1, "), "{line}");
    assert!(line.trim_end().ends_with("more"), "{line}");

    // The rail counts the ones past the sheet's height.
    let rows = render_rows(&mut app, 140, 30);
    assert!(
        rows.iter()
            .any(|row| row.contains("│ ● Long Addon Name 1 ")),
        "{rows:#?}"
    );
    assert!(rows.iter().any(|row| row.contains("+21 more")), "{rows:#?}");
    assert!(
        !rows
            .iter()
            .any(|row| row.contains("│ ● Long Addon Name 40")),
        "{rows:#?}"
    );
}

#[test]
fn selected_rows_are_tinted_as_in_the_addon_list() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let tint = app.ui_theme.roles.sheet_selected_row_style().bg;
    assert!(tint.is_some());
    let row_bg = |name: &str| {
        (0..buffer.area.height)
            .find_map(|y| {
                let line: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                line.find(name).map(|_| {
                    let x = line[..line.find(name).expect("name")].chars().count();
                    buffer[(u16::try_from(x).expect("x"), y)].bg
                })
            })
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(Some(row_bg("Bagnon")), tint);
    assert_ne!(Some(row_bg("AdiBags")), tint);
    // Muted is too faint on the tint: the selected row's version is plain text.
    let version_fg = |name: &str| {
        (0..buffer.area.height)
            .find_map(|y| {
                let line: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                line.find(name)?;
                let at = line.find("1.0.0")?;
                let x = line[..at].chars().count();
                Some(buffer[(u16::try_from(x).expect("x"), y)].fg)
            })
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(version_fg("Bagnon"), app.ui_theme.roles.text);
    assert_ne!(version_fg("AdiBags"), app.ui_theme.roles.text);
}

#[test]
fn the_rail_lights_up_the_addon_the_cursor_is_on() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    app.search_pane.selected_result = app
        .search_pane
        .results
        .iter()
        .position(|result| result.id == "bagnon");
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let rail_name = |name: &str| {
        let needle = format!("● {name}");
        (0..buffer.area.height)
            .find_map(|y| {
                let line: Vec<String> = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                let text = line.concat();
                let at = text.find(&needle)?;
                let x = text[..at].chars().count() + 2;
                Some(buffer[(u16::try_from(x).expect("x"), y)].modifier)
            })
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(rail_name("Bagnon").contains(ratatui::style::Modifier::BOLD));
    assert!(!rail_name("AdiBags").contains(ratatui::style::Modifier::BOLD));
}

#[test]
fn a_check_marks_addons_you_have_and_the_dot_wins_once_selected() {
    let mut app = install_app();
    app.dashboard = DashboardState::from_addons(vec![AddonRecord::new(
        "Bagnon",
        "Bagnon",
        SourceKind::Manual,
    )]);
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    let text = screen(&mut app);
    assert!(text.contains("✓ Bagnon"), "{text}");
    assert!(!text.contains("Installed"), "{text}");
    app.ui_theme.symbols = crate::theme::Symbols::SIMPLE;
    assert!(screen(&mut app).contains("+ Bagnon"));
    app.ui_theme.symbols = crate::theme::Symbols::FANCY;
    // A copy that isn't linked can be selected: then it shows the dot.
    mark(&mut app, "Bagnon");
    let text = screen(&mut app);
    assert!(text.contains("● Bagnon"), "{text}");
    assert!(!text.contains("✓ Bagnon"), "{text}");
}

#[test]
fn a_rate_limit_in_a_run_says_when_it_ends() {
    let mut app = install_app();
    search(&mut app, "known", vec![]);
    mark(&mut app, "Known Raid Tools");
    press(&mut app, KeyCode::Enter);
    pump(&mut app);
    let request =
        crate::app::direct_install::known_direct_request(&app.known_addons[0]).expect("request");
    let until = time::OffsetDateTime::now_utc() + time::Duration::minutes(20);
    apply_all(
        &mut app,
        AppMessage::BackgroundTask(AppTaskEvent::DirectInstallFinished {
            request,
            result: Err(SourceError::slow_down("test", Some(until))),
        }),
    );
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("GitHub is rate limited"), "{text}");
}

#[test]
fn a_long_run_keeps_the_addon_installing_now_in_view() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    search(
        &mut app,
        "addon",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    for name in &names {
        mark(&mut app, name);
    }
    press(&mut app, KeyCode::Enter);
    for name in &names[..19] {
        pump(&mut app);
        wago_installed(&mut app, &name.to_lowercase(), name);
    }
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("Installing 20 of 30"), "{text}");
    assert!(run_row(&text, "Addon 20").contains("Installing"), "{text}");
    assert!(!text.contains("Addon 01"), "{text}");
}

/// Marks the addons named `names` (searched as `addon`) and starts the run.
fn start_run_of(app: &mut App, names: &[String]) {
    search(
        app,
        "addon",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    for name in names {
        mark(app, name);
    }
    press(app, KeyCode::Enter);
}

/// The current Wago.io addon failed on folders of a linked addon named after `folder`,
/// so each failure has its own advice.
fn wago_failed_on_folder(app: &mut App, folder: &str) {
    let clash = FolderClash {
        linked: vec![(folder.to_string(), format!("{folder} Linked"))],
        ..FolderClash::default()
    };
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Err(
            SourceError::folders(SourceErrorKind::FoldersOfLinkedAddon, "linked", clash),
        ))),
    );
}

/// The run's lines at `width` columns, without the question drawn over them.
fn run_lines(app: &App, width: u16) -> Vec<String> {
    run_lines_in(app, width, 40)
}

/// `run_lines`, kept to `height` rows.
fn run_lines_in(app: &App, width: u16, height: u16) -> Vec<String> {
    app.batch_run_lines(width, height)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

fn curseforge_asks_about(app: &mut App, name: &str) {
    app.curseforge_mark = Some(crate::app::CurseForgeMark {
        names: vec![name.to_string()],
        folders: vec![name.to_string()],
    });
}

#[test]
fn the_curseforge_question_in_a_run_stays_on_the_addon_it_asks_about() {
    let mut app = install_app();
    let names: Vec<String> = ["Bagnon", "AdiBags", "Plater"]
        .iter()
        .map(ToString::to_string)
        .collect();
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    curseforge_asks_about(&mut app, "Bagnon");
    // Nothing starts while the question is open, and the screen stays on Bagnon.
    assert_eq!(pump(&mut app), None);
    let text = run_lines(&app, 78).join("\n");
    assert!(text.starts_with("Installing 1 of 3"), "{text}");
    assert!(
        run_row(&text, "Bagnon").contains("Needs your answer"),
        "{text}"
    );
    assert!(!run_row(&text, "AdiBags").contains("Installing"), "{text}");
    // The hint under the box still says the run is on, not the search's count.
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(text.contains("Installing. You can type"), "{text}");

    app.curseforge_mark = None;
    assert_eq!(started_wago_target(pump(&mut app)), "adibags");
    assert!(screen(&mut app).contains("Installing 2 of 3"));
}

#[test]
fn the_run_waits_for_the_curseforge_question_about_its_last_addon() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    pump(&mut app);
    wago_installed(&mut app, "adibags", "AdiBags");
    curseforge_asks_about(&mut app, "AdiBags");
    pump(&mut app);
    assert!(
        app.search_pane.batch.is_some(),
        "the run ended with the question open"
    );
    let text = run_lines(&app, 78).join("\n");
    assert!(text.starts_with("Installing 2 of 2"), "{text}");
    assert!(
        run_row(&text, "AdiBags").contains("Needs your answer"),
        "{text}"
    );

    app.curseforge_mark = None;
    pump(&mut app);
    assert!(app.search_pane.batch.is_none());
    assert!(screen(&mut app).contains("Installed 2 addons."));
}

#[test]
fn a_long_run_keeps_the_addon_installing_now_in_view_after_long_failures() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    start_run_of(&mut app, &names);
    for n in 1..=12 {
        pump(&mut app);
        wago_failed_on_folder(&mut app, &format!("Folder{n:02}"));
    }
    pump(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("Installing 13 of 30"), "{text}");
    assert!(run_row(&text, "Addon 13").contains("Installing"), "{text}");
    // The list starts at a row, not inside an earlier row's advice.
    let first = text
        .lines()
        .skip_while(|line| !line.contains("Installing 13 of 30"))
        .skip(2)
        .find(|line| !line.trim().is_empty())
        .expect("a row");
    assert!(first.contains("Addon "), "{text}");
}

#[test]
fn long_names_keep_the_words_and_advice_in_their_column() {
    let long = "A Very Long Addon Name That Goes On And On Forever".to_string();
    for simple in [false, true] {
        let mut app = install_app();
        if simple {
            app.ui_theme.symbols = crate::theme::Symbols::SIMPLE;
        }
        let names = vec![long.clone(), "Bagnon".to_string(), "AdiBags".to_string()];
        start_run_of(&mut app, &names);
        pump(&mut app);
        wago_failed_on_folder(&mut app, "Folder01");
        let request = PendingWagoInstallRequest {
            target: started_wago_target(pump(&mut app)),
            source: WagoInstallSource::SearchResult,
        };
        apply_all(
            &mut app,
            AppMessage::BackgroundTask(AppTaskEvent::WagoInstallFinished(Ok(
                WagoInstallTaskOutcome::NeedsConfirmation {
                    request,
                    inspection: WagoInstallInspection {
                        addon_id: "bagnon".to_string(),
                        addon_name: "Bagnon".to_string(),
                        parent_folder: "Bagnon".to_string(),
                        installed_folders: vec!["Bagnon".to_string()],
                        stability: crate::wago::WagoStability::Stable,
                        version: None,
                        existing_folders: vec!["Bagnon".to_string()],
                        tracked_parent: None,
                    },
                },
            ))),
        );
        for width in [78, 138] {
            let rows = run_lines(&app, width);
            let text = rows.join("\n");
            let failed = rows
                .iter()
                .position(|line| line.contains("A Very Long"))
                .unwrap_or_else(|| panic!("no long row:\n{text}"));
            // The advice wraps under itself, never back to the left edge.
            let row = &rows[failed];
            let word_at = row[..row.find("Folder01").expect("advice")].chars().count();
            let next = &rows[failed + 1];
            assert_eq!(
                next.len() - next.trim_start().len(),
                word_at,
                "{width}:\n{text}"
            );
            // The words of a row stay on it.
            assert!(
                run_row(&text, "Bagnon").ends_with("Needs your answer"),
                "{width}:\n{text}"
            );
        }
    }
}

#[test]
fn stopping_after_a_long_name_still_fits_at_80x24() {
    let mut app = install_app();
    let long = "A Very Long Addon Name That Goes On And On Forever".to_string();
    let mut names = vec![long.clone()];
    names.extend((1..=12).map(|n| format!("Addon {n:02}")));
    start_run_of(&mut app, &names);
    pump(&mut app);
    press(&mut app, KeyCode::Esc);
    let text = screen(&mut app);
    assert!(text.contains("Stopping after"), "{text}");
    assert!(!text.contains(" more"), "{text}");
    assert!(run_row(&text, "Addon 06").contains("Wago.io"), "{text}");
}

fn curseforge_is_running() -> bool {
    true
}

#[test]
fn the_answer_to_the_curseforge_question_stays_on_its_row() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string()];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    curseforge_asks_about(&mut app, "Bagnon");
    // CurseForge is running, so a yes changes nothing: the row says so after the run.
    app.curseforge_running = curseforge_is_running;
    app.apply(AppAction::CurseForge(crate::app::CurseForgeAction::Mark));
    pump(&mut app);
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(
        run_row(&text, "Bagnon").contains("CurseForge is running. Nothing changed."),
        "{text}"
    );
}

#[test]
fn a_long_name_is_not_cut_when_every_word_fits() {
    let mut app = install_app();
    let names = vec![
        "OmniCD - Party Cooldown Tracker".to_string(),
        "Bagnon".to_string(),
    ];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "omnicd - party cooldown tracker", &names[0]);
    let text = run_lines(&app, 78).join("\n");
    assert!(
        run_row(&text, "OmniCD - Party Cooldown Tracker").contains("Installed"),
        "{text}"
    );
}

#[test]
fn stopping_after_stays_in_the_header_while_the_curseforge_question_is_open() {
    let mut app = install_app();
    let names: Vec<String> = ["Bagnon", "AdiBags", "Plater"]
        .iter()
        .map(ToString::to_string)
        .collect();
    start_run_of(&mut app, &names);
    pump(&mut app);
    press(&mut app, KeyCode::Esc);
    wago_installed(&mut app, "bagnon", "Bagnon");
    curseforge_asks_about(&mut app, "Bagnon");
    pump(&mut app);
    let text = run_lines(&app, 78).join("\n");
    assert!(
        text.starts_with("Installing 1 of 3. Stopping after Bagnon."),
        "{text}"
    );
}

#[test]
fn a_rule_sits_under_the_results_header() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    search(
        &mut app,
        "addon",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    mark(&mut app, "Addon 01");
    for (width, height) in [(80, 24), (140, 40)] {
        let rows = render_rows(&mut app, width, height);
        let text = rows.join("\n");
        let header = rows
            .iter()
            .position(|line| line.contains("Addon ") && line.contains("Version"))
            .unwrap_or_else(|| panic!("no header:\n{text}"));
        assert!(rows[header + 1].contains("──────────"), "{text}");
        assert!(rows[header + 2].contains("Addon 01"), "{text}");
    }
}

#[test]
fn the_box_takes_no_text_between_two_installs_of_a_run() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    curseforge_asks_about(&mut app, "Bagnon");
    app.search_pane.focus = SearchFocus::Box;
    assert!(!app.install_running());
    assert_eq!(app.focused_text_box(), None);
    app.curseforge_mark = None;
    assert_eq!(app.focused_text_box(), None);
}

#[test]
fn a_long_name_keeps_its_column_as_its_row_changes() {
    let long = "A Very Long Addon Name That Goes On And On Forever".to_string();
    for simple in [false, true] {
        let mut app = install_app();
        if simple {
            app.ui_theme.symbols = crate::theme::Symbols::SIMPLE;
        }
        let names = vec![long.clone(), "Bagnon".to_string()];
        start_run_of(&mut app, &names);
        pump(&mut app);
        let column = |app: &App| {
            let text = run_lines(app, 78).join("\n");
            let row = run_row(&text, "Bagnon");
            let at = row[..row.find("Wago.io").expect("source")].chars().count();
            (at, text)
        };
        let (installing, text) = column(&app);
        assert!(
            text.contains("A Very Long Addon Name That Goes On"),
            "{text}"
        );
        wago_installed(&mut app, &long.to_lowercase(), &long);
        curseforge_asks_about(&mut app, &long);
        let (asking, text) = column(&app);
        assert!(text.contains("Needs your answer"), "{text}");
        app.curseforge_mark = None;
        pump(&mut app);
        let (next, _) = column(&app);
        assert_eq!((installing, asking), (next, next), "{text}");
    }
}

#[test]
fn a_long_run_keeps_the_addon_asked_about_in_view() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    start_run_of(&mut app, &names);
    for name in &names[..19] {
        pump(&mut app);
        wago_installed(&mut app, &name.to_lowercase(), name);
    }
    curseforge_asks_about(&mut app, "Addon 19");
    let text = run_lines_in(&app, 78, 12).join("\n");
    assert!(
        run_row(&text, "Addon 19").contains("Needs your answer"),
        "{text}"
    );
    assert!(!text.contains("Addon 01"), "{text}");
}

#[test]
fn the_addon_a_question_is_about_has_its_name_in_bold() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    curseforge_asks_about(&mut app, "Bagnon");
    let lines = app.batch_run_lines(78, 40);
    let name = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.starts_with("Bagnon"))
        .expect("Bagnon's name");
    assert!(
        name.style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD),
        "{name:?}"
    );
}

#[test]
fn the_cursor_row_stays_in_view_as_it_moves_down_the_results() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    search(
        &mut app,
        "addon",
        names
            .iter()
            .map(|name| result(&name.to_lowercase(), name))
            .collect(),
    );
    mark(&mut app, "Addon 01");
    for (width, height) in [(80, 24), (140, 40)] {
        for (index, name) in names.iter().enumerate() {
            app.search_pane.selected_result = Some(index);
            let rows = render_rows(&mut app, width, height);
            let text = rows.join("\n");
            assert!(
                text.lines()
                    .any(|line| line.contains('▌') && line.contains(name.as_str())),
                "{width}x{height}, cursor on {name}:\n{text}"
            );
            // The rule stays under the header, and the shown rows and the
            // two "more" counts add up to every result.
            let header = rows
                .iter()
                .position(|line| line.contains("Downloads") && line.contains("Version"))
                .expect("header");
            assert!(rows[header + 1].contains("──────────"), "{text}");
            let count = |marker: &str| {
                rows.iter()
                    .find_map(|line| {
                        let rest = line.split(marker).nth(1)?;
                        rest.split_whitespace().next()?.parse::<usize>().ok()
                    })
                    .unwrap_or(0)
            };
            // Result rows show their version.
            let shown = rows.iter().filter(|line| line.contains("1.0.0")).count();
            assert_eq!(count("↑ ") + shown + count("↓ "), 30, "{text}");
        }
    }
}

#[test]
fn the_box_looks_quiet_for_the_whole_run_and_wakes_after_it() {
    use ratatui::{buffer::Buffer, layout::Rect};
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    pump(&mut app);
    wago_installed(&mut app, "bagnon", "Bagnon");
    app.search_pane.focus = SearchFocus::Box;
    let roles = app.ui_theme.roles;
    let draw = |app: &App| {
        let area = Rect::new(0, 0, 40, 3);
        let mut buffer = Buffer::empty(area);
        app.render_search_input(area, &mut buffer);
        (buffer[(0, 0)].fg, buffer[(1, 1)].fg)
    };
    // Between two installs: no lemon border, the text dimmed.
    assert!(!app.install_running());
    let (border, text) = draw(&app);
    assert_eq!(border, roles.border);
    assert_eq!(Some(text), roles.muted.fg);

    pump(&mut app);
    wago_installed(&mut app, "adibags", "AdiBags");
    pump(&mut app);
    assert!(app.search_pane.batch.is_none());
    let (border, _) = draw(&app);
    assert_eq!(border, roles.lemon);
}
