//! Marking several Install results and installing them in one run. The
//! installs never run: each test answers for them with the events the
//! install task sends.

use super::*;
use crate::app::InstallRunAction;
use crate::app::dialog::{Question, ReplaceAsker};
use crate::app::direct_install::DirectInstallOutcome;
use crate::app::install_marks::{
    HeldInstallResult, HeldInstalls, InstallRunEnded, InstallRunHandle, ListReadAgain,
};
use crate::install_run::{
    HeldInstall, InstallEvent, InstallFrom, InstallResult, InstallTarget, InstalledPackage,
    ReplaceQuestion,
};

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

/// Applies what `actions` do, except the background work of a run, which it
/// returns: its downloads, and the installs from the packages it kept.
fn apply_actions(app: &mut App, actions: Vec<AppAction>) -> Vec<InstallRunAction> {
    let mut background = Vec::new();
    for action in actions {
        match action {
            AppAction::InstallRun(InstallRunAction::Start {
                addon_dir,
                wago_api_key,
                targets,
            }) => {
                app.install_run = Some(InstallRunHandle::for_tests(addon_dir.clone()));
                background.push(InstallRunAction::Start {
                    addon_dir,
                    wago_api_key,
                    targets,
                });
            }
            AppAction::InstallRun(run @ InstallRunAction::InstallHeld { .. }) => {
                background.push(run);
            }
            action => app.apply(action),
        }
    }
    background
}

/// A key press. Returns the background work of a run it started.
fn press(app: &mut App, code: KeyCode) -> Vec<InstallRunAction> {
    let mut background = Vec::new();
    for message in app.messages_for_key(KeyEvent::new(code, KeyModifiers::NONE)) {
        let actions = app.update(message);
        background.extend(apply_actions(app, actions));
    }
    background
}

/// Enter with addons marked: the addons the run downloads.
fn start(app: &mut App) -> Vec<InstallTarget> {
    match press(app, KeyCode::Enter).as_slice() {
        [InstallRunAction::Start { targets, .. }] => targets.clone(),
        other => panic!("expected the run to start, got {other:?}"),
    }
}

fn target_ids(targets: &[InstallTarget]) -> Vec<&str> {
    targets.iter().map(|target| target.id.as_str()).collect()
}

/// What the app does between events, as `process_background_events` does:
/// once a run is over it asks CurseForge's question, then shows how it went.
fn pump(app: &mut App) {
    for _ in 0..8 {
        let actions = app.install_batch_actions();
        if actions.is_empty() {
            return;
        }
        for action in actions {
            app.apply(action);
        }
    }
    panic!("the run never settles");
}

/// What the install task reports, and what the app does next.
fn event(app: &mut App, event: AppTaskEvent) {
    apply_all(app, AppMessage::BackgroundTask(event));
    pump(app);
}

fn step(app: &mut App, step: InstallEvent) {
    event(app, AppTaskEvent::InstallRunStep(step));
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

fn scan() -> AddonScanOutcome {
    AddonScanOutcome {
        path: PathBuf::from(ADDONS),
        summary: ScanSummary::default(),
        addons: Vec::new(),
        drift_report: DriftReport::empty(),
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

    // While they install, the run's own line takes over on a narrow sheet;
    // the column stays on a wide one, counting them by how they go (the rows
    // beside it name them).
    app.search_pane.focus = SearchFocus::Results;
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.batch.is_some());
    assert!(!screen(&mut app).contains("Selected ("));
    let rows = render_rows(&mut app, 140, 30);
    let rail = |rows: &[String]| -> Vec<String> {
        rows.iter()
            // The sheet's border, its rows, the column, the border (|'s in Simple).
            .filter_map(|row| {
                let cells: Vec<&str> = row.split(['│', '|']).collect();
                (cells.len() == 4).then(|| cells[2].trim().to_string())
            })
            .filter(|cell| !cell.is_empty())
            .collect()
    };
    assert_eq!(
        rail(&rows)[..2],
        ["Selected (2)", "○ 2 waiting"],
        "{rows:#?}"
    );
    assert!(!rail(&rows).iter().any(|cell| cell.contains("Bagnon")));

    // Each state has its count and mark, in one column.
    let batch = app.search_pane.batch.as_mut().expect("the run");
    batch.installed("bagnon", None, None);
    batch.failed("adi", "Try again later.".to_string());
    let rows = render_rows(&mut app, 140, 30);
    assert_eq!(
        rail(&rows)[..3],
        ["Selected (2)", "✓ 1 installed", "✗ 1 didn't install"],
        "{rows:#?}"
    );
    app.ui_theme.symbols = crate::theme::Symbols::SIMPLE;
    let rows = render_rows(&mut app, 140, 30);
    assert_eq!(
        rail(&rows)[..3],
        ["Selected (2)", "ok 1 installed", "x  1 didn't install"],
        "{rows:#?}"
    );
}

#[test]
fn the_selected_column_holds_its_place_from_the_start() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    // Before anything is selected the column is there, saying how to select.
    let before = render_rows(&mut app, 140, 30);
    let text = before.join("\n");
    assert!(text.contains("│ Selected (0)"), "{text}");
    assert!(text.contains("Select multiple with"), "{text}");
    // Its key reads as a key: "space" on a lemon pill, kept whole.
    {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let pill = (0..buffer.area.height)
            .find_map(|y| {
                let line: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                line.find(" space ").map(|byte| {
                    let x = u16::try_from(line[..byte].chars().count()).expect("x");
                    (x, y)
                })
            })
            .unwrap_or_else(|| panic!("{text}"));
        for x in pill.0..pill.0 + 7 {
            assert_eq!(buffer[(x, pill.1)].bg, app.ui_theme.roles.lemon);
        }
    }
    // Selecting one fills it in, and the results' columns stay where they were.
    let result_column = |rows: &[String]| {
        rows.iter()
            .find_map(|row| row.find("Version").map(|byte| row[..byte].chars().count()))
            .unwrap_or_else(|| panic!("{rows:#?}"))
    };
    let column = result_column(&before);
    mark(&mut app, "Bagnon");
    let after = render_rows(&mut app, 140, 30);
    let text = after.join("\n");
    assert!(text.contains("│ Selected (1)"), "{text}");
    assert!(!text.contains("Select multiple with"), "{text}");
    assert_eq!(result_column(&after), column);
    // The narrow sheet keeps its line, shown only once something is selected.
    app.search_pane.marks = Default::default();
    assert!(!screen(&mut app).contains("Selected ("));

    // Where space doesn't select, the column keeps its place but not the hint:
    // over the key box,
    let hint = |app: &mut App| {
        render_rows(app, 140, 30)
            .join("\n")
            .contains("Select multiple with")
    };
    assert!(hint(&mut app));
    app.search_pane.key_box = Some(Default::default());
    assert!(!hint(&mut app));
    assert!(
        render_rows(&mut app, 140, 30)
            .join("\n")
            .contains("│ Selected (0)")
    );
    app.search_pane.key_box = None;
    // and while one addon installs.
    app.search_pane = app
        .search_pane
        .start_install_check(&result("bagnon", "Bagnon"));
    app.wago_install_in_progress = true;
    assert!(!hint(&mut app));
}

#[test]
fn a_long_name_keeps_the_install_question_whole_beside_the_selected_column() {
    use crate::app::direct_install::{DirectInstallProvider, DirectInstallRequest};
    let mut app = install_app();
    let repo = "a-very-long-repository-name-for-an-addon"; // 40 characters
    app.search_pane.install_state = SearchInstallState::ConfirmDirect {
        request: DirectInstallRequest {
            provider: DirectInstallProvider::Github,
            target: format!("https://github.com/someone/{repo}"),
            display: format!("someone/{repo}"),
            github_asset: None,
        },
    };
    // The column narrows the card, so its question wraps; the card grows
    // to keep its keys.
    let rows = render_rows(&mut app, 92, 30);
    let text = rows.join("\n");
    assert!(text.contains("│ Selected (0)"), "{text}");
    // In the card, not only on the key line at the bottom.
    assert!(
        rows.iter()
            .any(|row| row.trim_start().starts_with('│') && row.contains("not now")),
        "{text}"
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
    assert!(rows.iter().any(|row| row.contains("+22 more")), "{rows:#?}");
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

fn started(app: &mut App, id: &str) {
    step(app, InstallEvent::Started { id: id.to_string() });
}

fn finished(app: &mut App, id: &str, result: InstallResult) {
    step(
        app,
        InstallEvent::Finished {
            id: id.to_string(),
            result,
        },
    );
}

fn package(name: &str) -> InstalledPackage {
    InstalledPackage {
        name: name.to_string(),
        parent_folder: name.to_string(),
        folders: vec![name.to_string()],
        warning: None,
    }
}

fn installed(app: &mut App, id: &str, name: &str) {
    finished(app, id, InstallResult::Installed(package(name)));
}

fn replace_question(name: &str, folders: &[&str]) -> ReplaceQuestion {
    ReplaceQuestion {
        name: name.to_string(),
        folders: folders.iter().map(ToString::to_string).collect(),
    }
}

/// The addon is downloaded, and its folder `name` is already there.
fn held(app: &mut App, id: &str, name: &str) {
    finished(
        app,
        id,
        InstallResult::Held(replace_question(name, &[name])),
    );
}

fn failed(app: &mut App, id: &str, kind: SourceErrorKind) {
    finished(
        app,
        id,
        InstallResult::Failed(SourceError::new(kind, "test")),
    );
}

fn not_tried(app: &mut App, id: &str) {
    finished(app, id, InstallResult::NotTried);
}

/// The install task is done with the downloads, and read the list again
/// (`list`), or not when nothing installed.
fn ended(app: &mut App, list: ListReadAgain) {
    event(
        app,
        AppTaskEvent::InstallRunEnded(InstallRunEnded {
            held: HeldInstalls::default(),
            list,
            crashed: None,
        }),
    );
}

fn downloads_done(app: &mut App) {
    ended(app, Some(Ok(scan())));
}

/// A yes installed the held addon from its kept package.
fn held_installed(app: &mut App, id: &str, name: &str) {
    event(
        app,
        AppTaskEvent::HeldInstallFinished {
            id: id.to_string(),
            result: HeldInstallResult::Installed(package(name)),
            list: Some(Ok(scan())),
        },
    );
}

/// A downloaded package kept for a yes, as the install task keeps one.
fn kept_package(id: &str, folders: &[&str]) -> HeldInstall {
    HeldInstall::keep(
        id,
        replace_question(id, folders),
        b"zip",
        Box::new(|_, _, _, _| Err("not installed in this test".into())),
    )
    .expect("kept")
}

fn run_question(id: &str, name: &str, source: &'static str, folders: &[&str]) -> Question {
    Question::ReplaceAddon {
        name: name.to_string(),
        source,
        asker: ReplaceAsker::Run(id.to_string()),
        folders: folders.iter().map(ToString::to_string).collect(),
        curseforge: false,
    }
}

fn answer(app: &mut App, key: char) -> Vec<InstallRunAction> {
    app.note_question_shown(Instant::now());
    press(app, KeyCode::Char(key))
}

#[test]
fn a_run_asks_before_it_reinstalls_an_addon_you_have_and_labels_its_row() {
    let mut app = install_app_with_bagnon_linked();
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    assert_eq!(target_ids(&start(&mut app)), ["bagnon", "adi"]);

    // Before it starts, the row already says it reinstalls.
    let text = screen(&mut app);
    assert!(run_row(&text, "Bagnon").contains("Reinstall"), "{text}");
    assert!(!run_row(&text, "AdiBags").contains("Reinstall"), "{text}");

    started(&mut app, "bagnon");
    started(&mut app, "adi");
    let text = screen(&mut app);
    assert!(run_row(&text, "Bagnon").contains("Reinstalling"), "{text}");

    // Its folders are already there: nothing changes for it, and its
    // question waits for the downloads.
    held(&mut app, "bagnon", "Bagnon");
    assert_eq!(app.active_question(), None);
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Bagnon").contains("Needs your answer"),
        "{text}"
    );
    installed(&mut app, "adi", "AdiBags");
    assert_eq!(app.active_question(), None);

    // Now it asks, as enter on it alone does.
    downloads_done(&mut app);
    assert_eq!(
        app.active_question(),
        Some(run_question("bagnon", "Bagnon", "Wago.io", &["Bagnon"]))
    );
    assert!(
        app.status_line.text.contains("asked to reinstall"),
        "{:?}",
        app.status_line
    );

    // Yes reinstalls it from the package the run kept.
    assert_eq!(
        answer(&mut app, 'y'),
        [InstallRunAction::InstallHeld {
            id: "bagnon".to_string()
        }]
    );
    assert_eq!(app.active_question(), None);
    assert!(
        app.status_line
            .text
            .contains("Reinstalling Bagnon from Wago.io"),
        "{:?}",
        app.status_line
    );
    let text = screen(&mut app);
    assert!(run_row(&text, "Bagnon").contains("Reinstalling"), "{text}");
    held_installed(&mut app, "bagnon", "Bagnon");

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
fn no_to_a_reinstall_in_a_run_keeps_your_copy_and_a_replaced_copy_says_installing() {
    let mut app = install_app_with_bagnon_linked_and(vec![AddonRecord::new(
        "AdiBags",
        "AdiBags",
        SourceKind::Manual,
    )]);
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    assert_eq!(target_ids(&start(&mut app)), ["bagnon", "adi"]);
    started(&mut app, "bagnon");
    started(&mut app, "adi");
    held(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adi", "AdiBags");
    ended(&mut app, None);

    // No to the reinstall keeps your copy, and the next question comes up.
    assert_eq!(
        app.active_question(),
        Some(run_question("bagnon", "Bagnon", "Wago.io", &["Bagnon"]))
    );
    answer(&mut app, 'n');

    // Yes to replacing a copy that isn't linked is an install, not a reinstall.
    assert_eq!(
        app.active_question(),
        Some(run_question("adi", "AdiBags", "Wago.io", &["AdiBags"]))
    );
    assert!(
        app.status_line.text.contains("asked to replace"),
        "{:?}",
        app.status_line
    );
    assert_eq!(
        answer(&mut app, 'y'),
        [InstallRunAction::InstallHeld {
            id: "adi".to_string()
        }]
    );
    assert!(
        app.status_line
            .text
            .contains("Installing AdiBags from Wago.io"),
        "{:?}",
        app.status_line
    );
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Bagnon").contains("Kept your copy"),
        "{text}"
    );
    let adi = run_row(&text, "AdiBags");
    assert!(
        adi.contains("Installing") && !adi.contains("Reinstall"),
        "{adi}"
    );
}

#[test]
fn enter_downloads_the_marked_addons_together_and_says_how_it_went() {
    let mut app = install_app();
    search(
        &mut app,
        "known",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "AdiBags");
    let known_id = app.search_pane.marks.items()[1].id().to_string();
    let known =
        crate::app::direct_install::known_direct_request(&app.known_addons[0]).expect("request");

    // One run for all of them, in the order selected, each from its source.
    // The known addon installs from GitHub without asking first.
    let background = press(&mut app, KeyCode::Enter);
    let [
        InstallRunAction::Start {
            addon_dir,
            wago_api_key,
            targets,
        },
    ] = background.as_slice()
    else {
        panic!("expected the run to start, got {background:?}");
    };
    assert_eq!(addon_dir, &PathBuf::from(ADDONS));
    assert_eq!(wago_api_key, &app.wago_api_key);
    assert_eq!(
        targets,
        &[
            InstallTarget {
                id: "bagnon".to_string(),
                from: InstallFrom::Wago {
                    target: "bagnon".to_string()
                },
            },
            InstallTarget {
                id: known_id.clone(),
                from: InstallFrom::Github {
                    target: known.target
                },
            },
            InstallTarget {
                id: "adi".to_string(),
                from: InstallFrom::Wago {
                    target: "adi".to_string()
                },
            },
        ]
    );
    assert!(app.search_pane.batch.is_some());
    assert!(app.install_running());
    assert!(app.search_pane.pending_direct_install().is_none());
    let keys = key_line(&mut app);
    assert!(keys.contains("Installing 1 of 3."), "{keys}");
    assert!(keys.contains("esc stop"), "{keys}");
    assert!(!keys.contains("after this one"), "{keys}");

    // Their requests are out at the same time.
    for id in ["bagnon", known_id.as_str(), "adi"] {
        started(&mut app, id);
    }
    let text = screen(&mut app);
    assert!(text.contains("Installing 1 of 3"), "{text}");
    assert!(
        run_row(&text, "Bagnon").contains("Wago.io  Installing"),
        "{text}"
    );
    assert!(
        run_row(&text, "Known Raid Tools").contains("GitHub   Installing"),
        "{text}"
    );
    assert!(run_row(&text, "AdiBags").contains("Installing"), "{text}");
    // Other keys do nothing while they install.
    assert!(
        app.messages_for_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );

    installed(&mut app, "bagnon", "Bagnon");
    let text = screen(&mut app);
    assert!(text.contains("Installing 2 of 3"), "{text}");
    assert!(run_row(&text, "Bagnon").contains("Installed"), "{text}");
    assert!(
        app.status_line.text.contains("Installing 2 of 3"),
        "{:?}",
        app.status_line
    );
    installed(&mut app, &known_id, "KnownRaidTools");

    // AdiBags fails on its own: the others are installed all the same.
    failed(&mut app, "adi", SourceErrorKind::NotFound);
    // The run is over once the install task says its downloads are done.
    assert!(app.search_pane.batch.is_some());
    downloads_done(&mut app);
    assert!(app.search_pane.batch.is_none());
    assert!(!app.install_running());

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
    assert_eq!(target_ids(&start(&mut app)), ["adi"]);
}

#[test]
fn addons_the_run_never_asked_for_say_not_tried() {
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
    start(&mut app);
    started(&mut app, "bagnon");
    // Without a connection the install task asks for none of the rest.
    failed(&mut app, "bagnon", SourceErrorKind::NoConnection);
    not_tried(&mut app, "adi");
    not_tried(&mut app, "arken");
    ended(&mut app, None);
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
fn esc_during_the_run_stops_it_and_leaves_the_rest_untried() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    start(&mut app);
    started(&mut app, "bagnon");
    started(&mut app, "adi");
    // Esc tells the install task to stop.
    assert!(
        app.update(AppMessage::SearchStopBatch)
            .contains(&AppAction::InstallRun(InstallRunAction::Stop))
    );
    press(&mut app, KeyCode::Esc);
    // The sheet stays open and says so.
    assert_eq!(app.dashboard.detail_mode, DetailMode::Search);
    // A stopping run no longer counts: nothing more installs.
    let text = screen(&mut app);
    assert!(text.contains("Stopping."), "{text}");
    assert!(!text.contains("Installing 1 of 2"), "{text}");
    let keys = key_line(&mut app);
    assert!(keys.contains("Stopping."), "{keys}");
    assert!(!keys.contains("esc"), "{keys}");
    // Esc again has nothing more to stop.
    assert!(app.update(AppMessage::SearchStopBatch).is_empty());

    // Bagnon's folders were changing, so it finished. AdiBags's download
    // was dropped. The status still says the run is stopping.
    installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(app.status_line.kind, StatusKind::Note);
    assert!(
        app.status_line.text.contains("Stopping") && !app.status_line.text.contains("Installing"),
        "{:?}",
        app.status_line
    );
    not_tried(&mut app, "adi");
    downloads_done(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert!(key_line(&mut app).contains("enter install the rest"));
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn a_stopped_run_asks_nothing_and_drops_the_packages_it_kept() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    start(&mut app);
    held(&mut app, "bagnon", "Bagnon");
    started(&mut app, "adi");
    press(&mut app, KeyCode::Esc);
    not_tried(&mut app, "adi");

    let package = kept_package("bagnon", &["Bagnon"]);
    let path = package.package_path().to_path_buf();
    assert!(path.exists());
    event(
        &mut app,
        AppTaskEvent::InstallRunEnded(InstallRunEnded {
            held: HeldInstalls::new(vec![package]),
            list: None,
            crashed: None,
        }),
    );
    // Bagnon was downloaded, but nothing is asked and nothing changed.
    assert_eq!(app.active_question(), None);
    assert!(!path.exists(), "the kept package is still there");
    assert!(app.search_pane.batch.is_none());
    let text = screen(&mut app);
    assert!(text.contains("! Installed none of the 2 addons."), "{text}");
    assert!(run_row(&text, "Bagnon").contains("Not tried"), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert_eq!(marked_names(&app), ["Bagnon", "AdiBags"]);
}

#[test]
fn the_packages_a_run_keeps_go_with_a_no_with_the_run_and_when_lemonup_quits() {
    let mut app = install_app();
    let keep = |app: &mut App, ids: &[&str]| -> Vec<PathBuf> {
        let packages: Vec<HeldInstall> =
            ids.iter().map(|id| kept_package(id, &["Folder"])).collect();
        let paths = packages
            .iter()
            .map(|package| package.package_path().to_path_buf())
            .collect();
        app.apply(AppAction::InstallRun(InstallRunAction::Keep(
            HeldInstalls::new(packages),
        )));
        paths
    };

    app.install_run = Some(InstallRunHandle::for_tests(PathBuf::from(ADDONS)));
    let paths = keep(&mut app, &["a", "b"]);
    assert_eq!(
        app.install_run.as_ref().expect("run").held_ids(),
        ["a", "b"]
    );
    assert!(paths.iter().all(|path| path.exists()));
    // A no drops that addon's package only.
    app.apply(AppAction::InstallRun(InstallRunAction::Drop(vec![
        "a".to_string(),
    ])));
    assert!(!paths[0].exists());
    assert!(paths[1].exists());
    assert_eq!(app.install_run.as_ref().expect("run").held_ids(), ["b"]);
    // The end of the run drops what is left.
    app.apply(AppAction::InstallRun(InstallRunAction::End));
    assert!(!paths[1].exists());
    assert!(app.install_run.is_none());

    // Packages that arrive when the run is gone are not kept.
    let paths = keep(&mut app, &["c"]);
    assert!(!paths[0].exists());

    // Quitting with a question open drops them too.
    app.install_run = Some(InstallRunHandle::for_tests(PathBuf::from(ADDONS)));
    let paths = keep(&mut app, &["d"]);
    assert!(paths[0].exists());
    app.apply(AppAction::Quit);
    assert!(!paths[0].exists());
}

#[test]
fn no_to_replacing_a_copy_keeps_it_and_the_next_question_comes() {
    let mut app = install_app();
    let names: Vec<String> = ["Bagnon", "AdiBags", "Plater"]
        .iter()
        .map(ToString::to_string)
        .collect();
    start_run_of(&mut app, &names);
    held(&mut app, "bagnon", "Bagnon");
    installed(&mut app, "adibags", "AdiBags");
    held(&mut app, "plater", "Plater");
    downloads_done(&mut app);

    // One question at a time, in the order selected.
    assert_eq!(
        app.active_question(),
        Some(run_question("bagnon", "Bagnon", "Wago.io", &["Bagnon"]))
    );
    // A no keeps your copy, and its package goes.
    assert!(
        app.update(AppMessage::InstallRunKeep("bagnon".to_string()))
            .contains(&AppAction::InstallRun(InstallRunAction::Drop(vec![
                "bagnon".to_string()
            ])))
    );
    assert!(answer(&mut app, 'n').is_empty());

    assert_eq!(
        app.active_question(),
        Some(run_question("plater", "Plater", "Wago.io", &["Plater"]))
    );
    // A y typed before this question was drawn doesn't answer it.
    assert!(press(&mut app, KeyCode::Char('y')).is_empty());
    assert_eq!(
        app.active_question(),
        Some(run_question("plater", "Plater", "Wago.io", &["Plater"]))
    );
    assert!(answer(&mut app, 'n').is_empty());
    pump(&mut app);

    let text = screen(&mut app);
    // Keeping your copy is no problem: the sheet agrees with the status bar.
    assert!(text.contains("✓ Installed 1 of 3."), "{text}");
    assert_eq!(app.status_line.kind, StatusKind::Done);
    for name in ["Bagnon", "Plater"] {
        assert!(run_row(&text, name).contains("Kept your copy"), "{text}");
    }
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
    assert_eq!(target_ids(&start(&mut app)), ["bagnon"]);
    started(&mut app, "bagnon");
    installed(&mut app, "bagnon", "Bagnon");
    downloads_done(&mut app);
    let text = screen(&mut app);
    assert!(text.contains("✓ Installed 1 addon."), "{text}");
    assert!(text.contains("It's in your addon list now."), "{text}");
    assert!(app.search_pane.marks.is_empty());
}

#[test]
fn a_known_addons_folders_in_the_way_still_ask_and_name_them() {
    let mut app = install_app();
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "Bagnon");
    let known_id = app.search_pane.marks.items()[0].id().to_string();
    start(&mut app);
    finished(
        &mut app,
        &known_id,
        InstallResult::Held(replace_question("KnownRaidTools", &["KnownRaidTools"])),
    );
    installed(&mut app, "bagnon", "Bagnon");
    downloads_done(&mut app);

    assert_eq!(
        app.active_question(),
        Some(run_question(
            &known_id,
            "KnownRaidTools",
            "GitHub",
            &["KnownRaidTools"]
        ))
    );
    // The list stays under the question, and the row says it waits on you.
    let text = render_rows(&mut app, 140, 41).join("\n");
    assert!(text.contains("Needs your answer"), "{text}");
    assert!(text.contains("Bagnon"), "{text}");
    app.note_question_shown(Instant::now());

    // Yes installs it from its kept package.
    let yes = app.messages_for_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(yes, vec![AppMessage::InstallRunReplace(known_id.clone())]);
    assert!(
        app.update(AppMessage::InstallRunReplace(known_id.clone()))
            .contains(&AppAction::InstallRun(InstallRunAction::InstallHeld {
                id: known_id.clone()
            }))
    );
    // An answer about an addon that isn't asked about does nothing.
    assert!(
        app.update(AppMessage::InstallRunReplace("bagnon".to_string()))
            .is_empty()
    );
    assert!(
        app.update(AppMessage::InstallRunKeep("bagnon".to_string()))
            .is_empty()
    );
    // Enter never answers it.
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.active_question().is_some());

    // No keeps your copy.
    press(&mut app, KeyCode::Char('n'));
    pump(&mut app);
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Known Raid Tools").contains("Kept your copy"),
        "{text}"
    );
}

#[test]
fn a_yes_that_finds_other_folders_in_the_way_asks_again_and_names_them() {
    let mut app = install_app();
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    start(&mut app);
    held(&mut app, "bagnon", "Bagnon");
    ended(&mut app, None);
    assert_eq!(answer(&mut app, 'y').len(), 1);

    // Another folder of the package is there now: nothing was replaced, and
    // the package is kept for the new question.
    let folders = ["Bagnon", "Bagnon_Config"];
    let package = kept_package("bagnon", &folders);
    let path = package.package_path().to_path_buf();
    event(
        &mut app,
        AppTaskEvent::HeldInstallFinished {
            id: "bagnon".to_string(),
            result: HeldInstallResult::AsksAgain(
                replace_question("Bagnon", &folders),
                HeldInstalls::new(vec![package]),
            ),
            list: None,
        },
    );
    assert_eq!(
        app.active_question(),
        Some(run_question("bagnon", "Bagnon", "Wago.io", &folders))
    );
    assert_eq!(
        app.install_run.as_ref().expect("run").held_ids(),
        ["bagnon"]
    );
    assert!(path.exists());
    // The yes to the first question doesn't answer this one.
    assert!(press(&mut app, KeyCode::Char('y')).is_empty());
    assert_eq!(
        answer(&mut app, 'y'),
        [InstallRunAction::InstallHeld {
            id: "bagnon".to_string()
        }]
    );
}

#[test]
fn a_yes_that_takes_a_folder_another_question_offered_fails_that_addon_without_asking() {
    let mut app = install_app();
    let names = vec![
        "Bagnon".to_string(),
        "AdiBags".to_string(),
        "Combuctor".to_string(),
    ];
    start_run_of(&mut app, &names);
    // Two of them would replace the same copy, and one something else.
    for (id, name, folders) in [
        ("bagnon", "Bagnon", ["Shared"]),
        ("adibags", "AdiBags", ["shared"]),
        ("combuctor", "Combuctor", ["Combuctor"]),
    ] {
        finished(
            &mut app,
            id,
            InstallResult::Held(replace_question(name, &folders)),
        );
    }
    let kept: Vec<HeldInstall> = ["bagnon", "adibags", "combuctor"]
        .iter()
        .map(|id| kept_package(id, &["Folder"]))
        .collect();
    let adibags_package = kept[1].package_path().to_path_buf();
    event(
        &mut app,
        AppTaskEvent::InstallRunEnded(InstallRunEnded {
            held: HeldInstalls::new(kept),
            list: None,
            crashed: None,
        }),
    );
    assert_eq!(answer(&mut app, 'y').len(), 1);
    event(
        &mut app,
        AppTaskEvent::HeldInstallFinished {
            id: "bagnon".to_string(),
            result: HeldInstallResult::Installed(InstalledPackage {
                name: "Bagnon".to_string(),
                parent_folder: "Bagnon".to_string(),
                folders: vec!["Bagnon".to_string(), "Shared".to_string()],
                warning: None,
            }),
            list: Some(Ok(scan())),
        },
    );

    // The folder is Bagnon's now, so the question about it is never asked:
    // the next question is about the addon whose copy is still there.
    assert_eq!(
        app.active_question(),
        Some(run_question(
            "combuctor",
            "Combuctor",
            "Wago.io",
            &["Combuctor"]
        ))
    );
    assert!(
        !app.install_run
            .as_ref()
            .expect("run")
            .held_ids()
            .contains(&"adibags")
    );
    assert!(!adibags_package.exists());
    answer(&mut app, 'n');
    let text = screen(&mut app);
    assert!(
        run_row(&text, "AdiBags").contains("shared belongs to Bagnon, which LemonUp already keeps"),
        "{text}"
    );
    assert!(marked_names(&app).contains(&"AdiBags".to_string()));
}

#[test]
fn a_held_install_that_fails_says_why_and_the_next_question_comes() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    held(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adibags", "AdiBags");
    ended(&mut app, None);
    answer(&mut app, 'y');
    let clash = FolderClash {
        linked: vec![("Bagnon".to_string(), "Bagnon Linked".to_string())],
        ..FolderClash::default()
    };
    event(
        &mut app,
        AppTaskEvent::HeldInstallFinished {
            id: "bagnon".to_string(),
            result: HeldInstallResult::Failed(SourceError::folders(
                SourceErrorKind::FoldersOfLinkedAddon,
                "linked",
                clash,
            )),
            list: None,
        },
    );
    let text = run_lines(&app, 138).join("\n");
    assert!(run_row(&text, "Bagnon").contains("Bagnon Linked"), "{text}");
    assert_eq!(
        app.active_question(),
        Some(run_question("adibags", "AdiBags", "Wago.io", &["AdiBags"]))
    );
}

#[test]
fn a_list_that_was_not_read_again_stops_the_run_before_its_questions() {
    let mut app = install_app();
    search(
        &mut app,
        "bags",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    start(&mut app);
    installed(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adi", "AdiBags");
    // AdiBags's question would be about a list LemonUp can't read: the run
    // stops here.
    ended(&mut app, Some(Err("database is locked".to_string())));
    assert_eq!(app.active_question(), None);
    assert!(app.search_pane.batch.is_none());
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
fn a_list_that_was_not_read_after_a_yes_stops_the_questions() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    held(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adibags", "AdiBags");
    ended(&mut app, None);
    answer(&mut app, 'y');
    event(
        &mut app,
        AppTaskEvent::HeldInstallFinished {
            id: "bagnon".to_string(),
            result: HeldInstallResult::Installed(package("Bagnon")),
            list: Some(Err("database is locked".to_string())),
        },
    );
    assert_eq!(app.active_question(), None);
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert!(text.contains("Reload the game interface"), "{text}");
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn a_list_that_was_not_read_after_a_yes_says_so_on_the_addon_that_yes_installed() {
    let mut app = install_app();
    let names = vec![
        "Bagnon".to_string(),
        "AdiBags".to_string(),
        "Plater".to_string(),
    ];
    start_run_of(&mut app, &names);
    for (id, name, folders) in [
        ("bagnon", "Bagnon", vec!["Bagnon"]),
        ("adibags", "AdiBags", vec!["Shared"]),
    ] {
        finished(
            &mut app,
            id,
            InstallResult::Held(replace_question(name, &folders)),
        );
    }
    installed(&mut app, "plater", "Plater");
    ended(&mut app, None);
    answer(&mut app, 'y');
    // Bagnon installs and takes the folder AdiBags asked about, so AdiBags
    // fails last. The list is about Bagnon's install all the same.
    event(
        &mut app,
        AppTaskEvent::HeldInstallFinished {
            id: "bagnon".to_string(),
            result: HeldInstallResult::Installed(InstalledPackage {
                name: "Bagnon".to_string(),
                parent_folder: "Bagnon".to_string(),
                folders: vec!["Bagnon".to_string(), "Shared".to_string()],
                warning: None,
            }),
            list: Some(Err("database is locked".to_string())),
        },
    );
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 200, 40).join("\n");
    assert!(
        run_row(&text, "Bagnon").contains("couldn't read your addon list again"),
        "{text}"
    );
    assert!(
        !run_row(&text, "Plater").contains("couldn't read"),
        "{text}"
    );
}

#[test]
fn what_a_source_says_about_an_install_stays_on_its_row_through_the_curseforge_answer() {
    let mut app = install_app();
    let _game = use_markable_curseforge(&mut app, &[("Bagnon", &["Bagnon"])]);
    let names = vec!["Bagnon".to_string()];
    start_run_of(&mut app, &names);
    finished(
        &mut app,
        "bagnon",
        InstallResult::Installed(InstalledPackage {
            warning: Some("Check that it loads.".to_string()),
            ..package("Bagnon")
        }),
    );
    downloads_done(&mut app);
    assert!(app.curseforge_mark.is_some());
    // Yes marks it in CurseForge: that part of the row goes, the rest stays.
    answer(&mut app, 'y');
    pump(&mut app);
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(
        run_row(&text, "Bagnon").contains("Check that it loads."),
        "{text}"
    );
    assert!(!run_row(&text, "Bagnon").contains("CurseForge"), "{text}");
}

#[test]
fn esc_while_a_yes_installs_lets_it_finish_and_asks_nothing_more() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    held(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adibags", "AdiBags");
    ended(&mut app, None);
    answer(&mut app, 'y');
    // Bagnon's folders are changing: esc stops what comes after it.
    press(&mut app, KeyCode::Esc);
    assert!(
        app.status_line.text.contains("Stopping"),
        "{:?}",
        app.status_line
    );
    assert!(screen(&mut app).contains("Stopping."));
    held_installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(app.active_question(), None);
    assert!(app.search_pane.batch.is_none());
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 2."), "{text}");
    assert!(run_row(&text, "Bagnon").contains('✓'), "{text}");
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    assert_eq!(marked_names(&app), ["AdiBags"]);
}

#[test]
fn a_run_whose_task_stopped_unexpectedly_ends_and_leaves_the_rest_untried() {
    let mut app = install_app();
    let names = vec![
        "Bagnon".to_string(),
        "AdiBags".to_string(),
        "Plater".to_string(),
    ];
    start_run_of(&mut app, &names);
    installed(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adibags", "AdiBags");
    started(&mut app, "plater");
    event(
        &mut app,
        AppTaskEvent::InstallRunEnded(InstallRunEnded {
            held: HeldInstalls::default(),
            list: Some(Ok(scan())),
            crashed: Some("task panicked".to_string()),
        }),
    );
    // Its kept packages went with it: nothing is asked.
    assert_eq!(app.active_question(), None);
    assert!(app.search_pane.batch.is_none());
    assert!(!app.install_running());
    let text = screen(&mut app);
    assert!(text.contains("! Installed 1 of 3."), "{text}");
    for name in ["AdiBags", "Plater"] {
        assert!(run_row(&text, name).contains("Not tried"), "{text}");
    }
}

#[test]
fn the_curseforge_note_of_an_addon_in_a_run_shows_in_the_summary() {
    let mut app = install_app();
    let _game = use_curseforge(&mut app, &["Bagnon"]);
    search(&mut app, "bags", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Bagnon");
    start(&mut app);
    installed(&mut app, "bagnon", "Bagnon");
    downloads_done(&mut app);
    assert!(app.search_pane.batch.is_none());
    let text = screen(&mut app);
    assert!(
        run_row(&text, "Bagnon").contains("CurseForge also manages it."),
        "{text}"
    );
}

#[test]
fn a_source_asking_to_slow_down_stops_only_its_own_addons() {
    let mut app = install_app();
    search(&mut app, "known", vec![result("bagnon", "Bagnon")]);
    mark(&mut app, "Known Raid Tools");
    mark(&mut app, "Bagnon");
    let known_id = app.search_pane.marks.items()[0].id().to_string();
    start(&mut app);
    failed(&mut app, &known_id, SourceErrorKind::SlowDown);
    // GitHub's rate limit doesn't keep Bagnon from Wago.io.
    installed(&mut app, "bagnon", "Bagnon");
    downloads_done(&mut app);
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
    start(&mut app);
    failed(&mut app, "bagnon", SourceErrorKind::KeyRejected);
    not_tried(&mut app, "adi");
    ended(&mut app, None);
    let text = screen(&mut app);
    assert!(run_row(&text, "AdiBags").contains("Not tried"), "{text}");
    // The key box doesn't open in the middle of the summary.
    assert!(app.search_pane.key_box.is_none());
}

#[test]
fn addons_that_failed_the_same_way_share_a_line() {
    let mut app = install_app();
    let names: Vec<String> = ["Aa", "Bb", "Cc"].iter().map(ToString::to_string).collect();
    start_run_of(&mut app, &names);
    for name in &names {
        failed(&mut app, &name.to_lowercase(), SourceErrorKind::NotFound);
    }
    ended(&mut app, None);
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
    start(&mut app);
    held(&mut app, "bagnon", "Bagnon");
    ended(&mut app, None);
    answer(&mut app, 'n');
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
fn the_count_is_of_the_addons_that_are_done_plus_one() {
    let mut app = install_app();
    search(
        &mut app,
        "known",
        vec![result("bagnon", "Bagnon"), result("adi", "AdiBags")],
    );
    mark(&mut app, "Bagnon");
    mark(&mut app, "AdiBags");
    mark(&mut app, "Known Raid Tools");
    let known_id = app.search_pane.marks.items()[2].id().to_string();
    start(&mut app);
    for id in ["bagnon", "adi", known_id.as_str()] {
        started(&mut app, id);
    }
    assert!(screen(&mut app).contains("Installing 1 of 3"));
    // The one that ends first counts, whichever it is.
    installed(&mut app, &known_id, "KnownRaidTools");
    assert!(screen(&mut app).contains("Installing 2 of 3"));
    // An addon left untried is done too, and a held one is not.
    not_tried(&mut app, "adi");
    assert!(screen(&mut app).contains("Installing 3 of 3"));
    held(&mut app, "bagnon", "Bagnon");
    let batch = app.search_pane.batch.as_ref().expect("run");
    assert_eq!((batch.shown_position(), batch.total()), (3, 3));
}

#[test]
fn a_rate_limit_in_a_run_says_when_it_ends() {
    let mut app = install_app();
    search(&mut app, "known", vec![]);
    mark(&mut app, "Known Raid Tools");
    let known_id = app.search_pane.marks.items()[0].id().to_string();
    start(&mut app);
    let until = time::OffsetDateTime::now_utc() + time::Duration::minutes(20);
    finished(
        &mut app,
        &known_id,
        InstallResult::Failed(SourceError::slow_down("test", Some(until))),
    );
    ended(&mut app, None);
    let text = screen(&mut app);
    assert!(text.contains("GitHub is rate limited"), "{text}");
}

#[test]
fn a_long_run_keeps_the_first_addon_still_installing_in_view() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    start_run_of(&mut app, &names);
    for name in &names[..19] {
        installed(&mut app, &name.to_lowercase(), name);
    }
    // Several are out at once: the list shows from the first of them.
    for name in &names[19..25] {
        started(&mut app, &name.to_lowercase());
    }
    let text = screen(&mut app);
    assert!(text.contains("Installing 20 of 30"), "{text}");
    for name in ["Addon 20", "Addon 21"] {
        assert!(run_row(&text, name).contains("Installing"), "{text}");
    }
    assert!(!text.contains("Addon 01"), "{text}");
}

/// The addon failed on a folder of a linked addon named after `folder`, so
/// each failure has its own advice.
fn failed_on_folder(app: &mut App, id: &str, folder: &str) {
    let clash = FolderClash {
        linked: vec![(folder.to_string(), format!("{folder} Linked"))],
        ..FolderClash::default()
    };
    finished(
        app,
        id,
        InstallResult::Failed(SourceError::folders(
            SourceErrorKind::FoldersOfLinkedAddon,
            "linked",
            clash,
        )),
    );
}

/// A game whose CurseForge record manages each `(name, folders)`, which
/// LemonUp can mark there. Keep the returned dir alive.
fn use_markable_curseforge(app: &mut App, managed: &[(&str, &[&str])]) -> tempfile::TempDir {
    let (temp, addons, record) = super::curseforge_mark::named_game(managed, None);
    app.effective_addon_dir = Some(addons);
    app.curseforge_files = vec![record];
    app.curseforge_can_mark = true;
    app.curseforge_running = || false;
    temp
}

#[test]
fn the_curseforge_question_comes_once_at_the_end_and_names_every_addon_it_manages() {
    let mut app = install_app();
    let _game = use_markable_curseforge(
        &mut app,
        &[("Bagnon", &["Bagnon"]), ("Plater", &["Plater"])],
    );
    let names: Vec<String> = ["Bagnon", "AdiBags", "Plater"]
        .iter()
        .map(ToString::to_string)
        .collect();
    start_run_of(&mut app, &names);
    // Nothing is asked while the others still install.
    installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(app.active_question(), None);
    let text = run_lines(&app, 138).join("\n");
    assert!(
        run_row(&text, "Bagnon").contains("CurseForge also manages it."),
        "{text}"
    );
    installed(&mut app, "adibags", "AdiBags");
    installed(&mut app, "plater", "Plater");
    assert_eq!(app.active_question(), None);

    // One question for all of them, once the run is done.
    downloads_done(&mut app);
    assert_eq!(
        app.active_question(),
        Some(Question::MarkIgnored {
            names: vec!["Bagnon".to_string(), "Plater".to_string()],
        })
    );
    // The run waits for the answer, and the hint under the box still says
    // it is on.
    assert!(
        app.search_pane.batch.is_some(),
        "the run ended with the question open"
    );
    let text = run_lines(&app, 78).join("\n");
    assert!(text.starts_with("Installing 3 of 3"), "{text}");
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(text.contains("Installing. You can type"), "{text}");

    // Skipping it leaves the note on their rows, and isn't asked again.
    answer(&mut app, 'n');
    pump(&mut app);
    assert_eq!(app.active_question(), None);
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(text.contains("Installed 3 addons."), "{text}");
    for name in ["Bagnon", "Plater"] {
        assert!(
            run_row(&text, name).contains("CurseForge also manages it."),
            "{text}"
        );
    }
    assert!(!run_row(&text, "AdiBags").contains("CurseForge"), "{text}");
}

#[test]
fn the_answer_to_the_curseforge_question_stays_on_the_rows_it_asked_about() {
    let mut app = install_app();
    let _game = use_markable_curseforge(&mut app, &[("Bagnon", &["Bagnon"])]);
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    installed(&mut app, "bagnon", "Bagnon");
    installed(&mut app, "adibags", "AdiBags");
    downloads_done(&mut app);
    assert!(app.curseforge_mark.is_some());
    // CurseForge was opened meanwhile, so a yes changes nothing: the row
    // says so after the run.
    app.curseforge_running = || true;
    answer(&mut app, 'y');
    pump(&mut app);
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 140, 40).join("\n");
    assert!(
        run_row(&text, "Bagnon").contains("CurseForge is running. Nothing changed."),
        "{text}"
    );
    assert!(!run_row(&text, "AdiBags").contains("CurseForge"), "{text}");
}

#[test]
fn a_run_that_cant_ask_about_curseforge_says_what_to_do_on_the_rows() {
    let mut app = install_app();
    let _game = use_markable_curseforge(&mut app, &[("Bagnon", &["Bagnon"])]);
    app.curseforge_running = || true;
    let names = vec!["Bagnon".to_string()];
    start_run_of(&mut app, &names);
    installed(&mut app, "bagnon", "Bagnon");
    downloads_done(&mut app);
    assert_eq!(app.active_question(), None);
    assert!(app.search_pane.batch.is_none());
    let text = render_rows(&mut app, 140, 40).join("\n");
    // The advice may wrap under itself, beside the Selected column.
    let row = text
        .lines()
        .position(|line| line.contains(" Bagnon  "))
        .unwrap_or_else(|| panic!("no row for Bagnon:\n{text}"));
    let advice = text
        .lines()
        .skip(row)
        .take(2)
        .flat_map(|line| line.split('│').nth(1).unwrap_or(line).split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        advice.contains("Mark it Ignored there. Quit CurseForge to have"),
        "{text}"
    );
}

#[test]
fn a_long_run_keeps_the_addon_installing_now_in_view_after_long_failures() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    start_run_of(&mut app, &names);
    for n in 1..=12 {
        failed_on_folder(&mut app, &format!("addon {n:02}"), &format!("Folder{n:02}"));
    }
    for name in &names[12..18] {
        started(&mut app, &name.to_lowercase());
    }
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
        failed_on_folder(&mut app, &long.to_lowercase(), "Folder01");
        held(&mut app, "bagnon", "Bagnon");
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
fn a_stopping_run_with_a_long_name_still_fits_at_80x24() {
    let mut app = install_app();
    let long = "A Very Long Addon Name That Goes On And On Forever".to_string();
    let mut names = vec![long.clone()];
    names.extend((1..=12).map(|n| format!("Addon {n:02}")));
    start_run_of(&mut app, &names);
    for name in &names[..6] {
        started(&mut app, &name.to_lowercase());
    }
    press(&mut app, KeyCode::Esc);
    let text = screen(&mut app);
    assert!(text.contains("Stopping."), "{text}");
    assert!(!text.contains(" more"), "{text}");
    assert!(run_row(&text, "Addon 06").contains("Wago.io"), "{text}");
}

#[test]
fn a_long_name_is_not_cut_when_every_word_fits() {
    let mut app = install_app();
    let names = vec![
        "OmniCD - Party Cooldown Tracker".to_string(),
        "Bagnon".to_string(),
    ];
    start_run_of(&mut app, &names);
    installed(&mut app, "omnicd - party cooldown tracker", &names[0]);
    let text = run_lines(&app, 78).join("\n");
    assert!(
        run_row(&text, "OmniCD - Party Cooldown Tracker").contains("Installed"),
        "{text}"
    );
}

#[test]
fn the_box_takes_no_text_for_the_whole_run() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    app.search_pane.focus = SearchFocus::Box;
    assert_eq!(app.focused_text_box(), None);
    installed(&mut app, "bagnon", "Bagnon");
    assert_eq!(app.focused_text_box(), None);
    // Nor while a question of the run is open, when nothing is installing.
    held(&mut app, "adibags", "AdiBags");
    downloads_done(&mut app);
    assert!(app.active_question().is_some());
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
        started(&mut app, &long.to_lowercase());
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
        held(&mut app, &long.to_lowercase(), &long);
        let (waiting, text) = column(&app);
        assert!(text.contains("Needs your answer"), "{text}");
        installed(&mut app, "bagnon", "Bagnon");
        ended(&mut app, None);
        let (asking, _) = column(&app);
        answer(&mut app, 'y');
        held_installed(&mut app, &long.to_lowercase(), &long);
        assert!(app.search_pane.batch.is_none());
        assert_eq!((installing, waiting), (asking, asking), "{text}");
    }
}

#[test]
fn a_long_run_keeps_the_addon_asked_about_in_view() {
    let mut app = install_app();
    let names: Vec<String> = (1..=30).map(|n| format!("Addon {n:02}")).collect();
    start_run_of(&mut app, &names);
    for (index, name) in names.iter().enumerate() {
        if index == 18 {
            held(&mut app, &name.to_lowercase(), name);
        } else {
            installed(&mut app, &name.to_lowercase(), name);
        }
    }
    downloads_done(&mut app);
    let text = run_lines_in(&app, 78, 12).join("\n");
    assert!(
        run_row(&text, "Addon 19").contains("Needs your answer"),
        "{text}"
    );
    assert!(!text.contains("Addon 01"), "{text}");
}

#[test]
fn only_the_addon_the_open_question_is_about_has_its_name_in_bold() {
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    held(&mut app, "bagnon", "Bagnon");
    held(&mut app, "adibags", "AdiBags");
    let bold = |app: &App, name: &str| {
        app.batch_run_lines(78, 40)
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.starts_with(name))
            .unwrap_or_else(|| panic!("{name}'s name"))
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)
    };
    // Both wait for an answer, and neither is asked yet.
    assert!(!bold(&app, "Bagnon"));
    assert!(!bold(&app, "AdiBags"));
    ended(&mut app, None);
    assert!(bold(&app, "Bagnon"));
    assert!(!bold(&app, "AdiBags"));
}

#[test]
fn the_box_looks_quiet_for_the_whole_run_and_wakes_after_it() {
    use ratatui::{buffer::Buffer, layout::Rect};
    let mut app = install_app();
    let names = vec!["Bagnon".to_string(), "AdiBags".to_string()];
    start_run_of(&mut app, &names);
    installed(&mut app, "bagnon", "Bagnon");
    app.search_pane.focus = SearchFocus::Box;
    let roles = app.ui_theme.roles;
    let draw = |app: &App| {
        let area = Rect::new(0, 0, 40, 3);
        let mut buffer = Buffer::empty(area);
        app.render_search_input(area, &mut buffer);
        (buffer[(0, 0)].fg, buffer[(1, 1)].fg)
    };
    // While the run is on: no lemon border, the text dimmed.
    let (border, text) = draw(&app);
    assert_eq!(border, roles.border);
    assert_eq!(Some(text), roles.muted.fg);

    installed(&mut app, "adibags", "AdiBags");
    downloads_done(&mut app);
    assert!(app.search_pane.batch.is_none());
    let (border, _) = draw(&app);
    assert_eq!(border, roles.lemon);
}

/// What a left click on every cell above the key line would do, at `width` by `height`.
fn clicks_anywhere(app: &mut App, width: u16, height: u16) -> Vec<(u16, u16, Vec<AppMessage>)> {
    let _ = render_rows(app, width, height);
    let mut clicks = Vec::new();
    // The last row is the key line, where a click runs the key.
    for row in 0..height - 1 {
        for column in 0..width {
            let messages = app.messages_for_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            });
            if !messages.is_empty() {
                clicks.push((column, row, messages));
            }
        }
    }
    clicks
}

#[test]
fn a_click_does_nothing_while_a_run_downloads_stops_or_asks() {
    for (width, height) in [(80, 24), (140, 40)] {
        let mut app = install_app();
        let names = ["Bagnon", "AdiBags", "Details"].map(str::to_string);
        start_run_of(&mut app, &names);
        started(&mut app, "bagnon");
        started(&mut app, "adibags");
        assert_eq!(clicks_anywhere(&mut app, width, height), vec![]);

        // While it stops.
        let mut stopping = install_app();
        start_run_of(&mut stopping, &names);
        started(&mut stopping, "bagnon");
        press(&mut stopping, KeyCode::Esc);
        assert_eq!(clicks_anywhere(&mut stopping, width, height), vec![]);

        // With the run's question open, which only the keyboard answers.
        held(&mut app, "bagnon", "Bagnon");
        installed(&mut app, "adibags", "AdiBags");
        installed(&mut app, "details", "Details");
        downloads_done(&mut app);
        assert!(app.active_question().is_some());
        assert_eq!(clicks_anywhere(&mut app, width, height), vec![]);
    }
}
