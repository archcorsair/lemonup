//! The mouse in the sheets' lists: every list takes a click on a row the same
//! way, a second click does what the list's enter does (space in Install),
//! and a click in Install's box puts the cursor back in it.

use super::*;
use crate::app::DashboardRowKind;
use crate::app::sheet::SheetTarget;

/// The sizes every list is checked at: the smallest supported and a wide one.
const SIZES: [(u16, u16); 2] = [(80, 24), (138, 36)];

fn backups(count: usize) -> Vec<BackupEntry> {
    (0..count)
        .map(|index| BackupEntry {
            file_name: format!("WTF-2026040{index}T120000.000Z.zip"),
            path: PathBuf::from(format!("/sandbox/WTF-{index}.zip")),
            label: format!("2026-04-0{index} 12:00:00.000Z"),
            size_bytes: 2048,
            made_at: OffsetDateTime::now_utc() - Duration::days(index as i64) - Duration::hours(1),
        })
        .collect()
}

fn open_settings(app: &mut App) {
    app.apply(AppAction::SetDetailMode(DetailMode::Config));
}

fn open_backups(app: &mut App) {
    app.apply(AppAction::SetDetailMode(DetailMode::Backup));
    app.backup_pane.backups = backups(9);
}

fn open_games(app: &mut App) {
    app.games.games = two_test_games();
    app.apply(AppAction::SetDetailMode(DetailMode::Games));
}

fn open_toc_editor(app: &mut App) {
    let index = app
        .dashboard
        .rows
        .iter()
        .position(|row| row.folder == "Second" && row.kind == DashboardRowKind::Parent)
        .expect("addon row");
    app.dashboard.list_state.select(Some(index));
    app.apply(AppAction::SetInspectOverlay(true));
    apply_all(app, AppMessage::TocEdit(TocEditMessage::Open));
}

/// Install after a search, the cursor still in the box.
fn open_install_results(app: &mut App) {
    app.apply(AppAction::SetDetailMode(DetailMode::Search));
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::WagoSearchFinished(Ok(WagoSearchOutcome {
            query: "result".to_string(),
            results: (0..30)
                .map(|index| sample_result(&format!("slug{index}"), &format!("Result {index}")))
                .collect(),
        }))),
    );
}

/// How to open each sheet with its list showing. A sheet without a cursor
/// list says so: a new sheet has to choose here.
fn open_list(kind: OverlayKind) -> Option<fn(&mut App)> {
    match kind {
        OverlayKind::Config => Some(open_settings),
        OverlayKind::Backup => Some(open_backups),
        OverlayKind::Games => Some(open_games),
        OverlayKind::TocEdit => Some(open_toc_editor),
        OverlayKind::Find => Some(super::find_sheet::open_find_results),
        OverlayKind::Search => Some(open_install_results),
        // Text that scrolls, with no cursor.
        OverlayKind::Inspect
        | OverlayKind::Help
        | OverlayKind::Install
        | OverlayKind::Update
        | OverlayKind::Confirm => None,
    }
}

const KINDS: [OverlayKind; 11] = [
    OverlayKind::Inspect,
    OverlayKind::Help,
    OverlayKind::Install,
    OverlayKind::Search,
    OverlayKind::Update,
    OverlayKind::Config,
    OverlayKind::Backup,
    OverlayKind::TocEdit,
    OverlayKind::Confirm,
    OverlayKind::Games,
    OverlayKind::Find,
];

/// The list rows the open sheet drew, where and which.
fn rows(app: &App) -> Vec<(Rect, usize)> {
    app.sheet_targets
        .borrow()
        .hits
        .iter()
        .filter_map(|hit| match hit.target {
            SheetTarget::Row(position) => Some((hit.area, position)),
            SheetTarget::SearchBox => None,
        })
        .collect()
}

fn area_of(app: &App, target: SheetTarget) -> Option<Rect> {
    app.sheet_targets
        .borrow()
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .map(|hit| hit.area)
}

fn click_messages(app: &App, column: u16, row: u16) -> Vec<AppMessage> {
    app.messages_for_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn click(app: &mut App, column: u16, row: u16) {
    for message in click_messages(app, column, row) {
        apply_all(app, message);
    }
}

/// Whether the cursor's mark is on the first row of `area`.
fn has_cursor(screen: &[String], area: Rect) -> bool {
    screen[usize::from(area.y)]
        .chars()
        .skip(usize::from(area.x))
        .take(usize::from(area.width))
        .any(|character| character == '▌')
}

/// A click on each row the list drew puts the cursor on that row, and only
/// there.
pub(super) fn every_row_takes_a_click(app: &mut App, width: u16, height: u16, name: &str) {
    let _ = render_rows(app, width, height);
    let drawn = rows(app);
    assert!(
        drawn.len() > 1,
        "{name} at {width}x{height}: the list drew {} rows for the mouse",
        drawn.len()
    );
    for (_, position) in drawn {
        let _ = render_rows(app, width, height);
        // Moving the cursor can scroll a row out of sight.
        let Some(area) = rows(app)
            .into_iter()
            .find(|(_, each)| *each == position)
            .map(|(area, _)| area)
        else {
            continue;
        };
        app.last_sheet_click.set(None);
        // Anywhere on the row, its last cell too.
        click(app, area.right() - 1, area.y);
        let screen = render_rows(app, width, height);
        let now = rows(app);
        let (area, _) = now
            .iter()
            .find(|(_, each)| *each == position)
            .unwrap_or_else(|| panic!("{name}: row {position} went out of sight"));
        assert!(
            has_cursor(&screen, *area),
            "{name} at {width}x{height}: a click on row {position} left the cursor elsewhere\n{}",
            screen.join("\n")
        );
        for (other, each) in &now {
            assert!(
                *each == position || !has_cursor(&screen, *other),
                "{name} at {width}x{height}: row {each} has the cursor after a click on row {position}"
            );
        }
    }
}

#[test]
fn a_click_moves_the_cursor_in_every_sheet_list() {
    for kind in KINDS {
        let Some(open) = open_list(kind) else {
            continue;
        };
        for (width, height) in SIZES {
            let mut app = app_for_tests(ShellMode::Dashboard);
            open(&mut app);
            let _ = render_rows(&mut app, width, height);
            assert_eq!(app.shell_ui.overlay.active, Some(kind));
            every_row_takes_a_click(&mut app, width, height, &format!("{kind:?}"));
        }
    }
}

#[test]
fn a_second_click_on_a_row_does_what_enter_does_there() {
    for kind in KINDS {
        let Some(open) = open_list(kind) else {
            continue;
        };
        let mut app = app_for_tests(ShellMode::Dashboard);
        open(&mut app);
        let _ = render_rows(&mut app, 80, 24);
        // Install's enter installs; a second click selects, as space does.
        let key = if kind == OverlayKind::Search {
            KeyCode::Char(' ')
        } else {
            KeyCode::Enter
        };
        let mut acted = false;
        for (_, position) in rows(&app) {
            let _ = render_rows(&mut app, 80, 24);
            let Some(area) = area_of(&app, SheetTarget::Row(position)) else {
                continue;
            };
            app.last_sheet_click.set(None);
            click(&mut app, area.x, area.y);
            // The list may scroll to keep the cursor in sight.
            let _ = render_rows(&mut app, 80, 24);
            let area = area_of(&app, SheetTarget::Row(position)).expect("row in sight");
            let expected = app.messages_for_key(KeyEvent::from(key));
            acted |= !expected.is_empty();
            assert_eq!(click_messages(&app, area.x, area.y), expected, "{kind:?}");
            // A third click starts over: the cursor is already there.
            assert!(click_messages(&app, area.x, area.y).is_empty(), "{kind:?}");
        }
        assert!(acted, "{kind:?}: no row did anything on a second click");
    }
}

#[test]
fn a_second_click_on_another_row_only_moves_the_cursor() {
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_settings(&mut app);
    let _ = render_rows(&mut app, 80, 24);
    let drawn = rows(&app);
    let (first, _) = drawn[1];
    let (second, _) = drawn[2];
    click(&mut app, first.x, first.y);
    let _ = render_rows(&mut app, 80, 24);
    assert_eq!(
        click_messages(&app, second.x, second.y),
        vec![AppMessage::ConfigSelectionNext]
    );
}

#[test]
fn install_selects_an_addon_on_a_second_click() {
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_install_results(&mut app);
    let _ = render_rows(&mut app, 80, 24);
    assert_eq!(app.search_pane.focus, SearchFocus::Box);
    let (area, position) = rows(&app)[2];
    // From the box, the first click takes the cursor to that result.
    click(&mut app, area.x, area.y);
    assert_eq!(app.search_pane.focus, SearchFocus::Results);
    assert_eq!(app.search_pane.selected_result, Some(position));
    let _ = render_rows(&mut app, 80, 24);
    click(&mut app, area.x, area.y);
    let id = app.search_pane.results[position].id.clone();
    assert!(app.search_pane.is_marked(&id));
}

#[test]
fn a_click_on_installs_box_puts_the_cursor_back_in_it() {
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_install_results(&mut app);
    let _ = render_rows(&mut app, 80, 24);
    let (area, _) = rows(&app)[1];
    click(&mut app, area.x, area.y);
    assert_eq!(app.search_pane.focus, SearchFocus::Results);

    let _ = render_rows(&mut app, 80, 24);
    let input = area_of(&app, SheetTarget::SearchBox).expect("box");
    assert_eq!(
        click_messages(&app, input.x + 4, input.y + 1),
        vec![AppMessage::SearchFocusBox]
    );
    click(&mut app, input.x + 4, input.y + 1);
    assert_eq!(app.search_pane.focus, SearchFocus::Box);
    // In the box already, a click there changes nothing.
    let _ = render_rows(&mut app, 80, 24);
    assert!(click_messages(&app, input.x + 4, input.y + 1).is_empty());
}

#[test]
fn a_click_does_nothing_where_the_arrow_keys_do_nothing() {
    // While a value is typed in Settings: not even two clicks on its row,
    // which would otherwise send enter and save what is half typed.
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_settings(&mut app);
    app.config_pane.selected_field = 0;
    apply_all(&mut app, AppMessage::ConfigToggleSelected);
    assert!(app.config_pane.edit.is_some());
    let _ = render_rows(&mut app, 80, 24);
    for (area, _) in rows(&app) {
        assert!(click_messages(&app, area.x, area.y).is_empty());
        assert!(click_messages(&app, area.x, area.y).is_empty());
    }

    // While a .toc field is typed.
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_toc_editor(&mut app);
    apply_all(&mut app, AppMessage::TocEdit(TocEditMessage::BeginEdit));
    assert!(app.toc_pane.edit.is_some());
    let _ = render_rows(&mut app, 80, 24);
    for (area, _) in rows(&app) {
        assert!(click_messages(&app, area.x, area.y).is_empty());
        assert!(click_messages(&app, area.x, area.y).is_empty());
    }

    // In Install's results while an install runs.
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_install_results(&mut app);
    let _ = render_rows(&mut app, 80, 24);
    let (area, _) = rows(&app)[0];
    click(&mut app, area.x, area.y);
    assert_eq!(app.search_pane.focus, SearchFocus::Results);
    app.wago_install_in_progress = true;
    let _ = render_rows(&mut app, 80, 24);
    for (area, _) in rows(&app) {
        assert!(click_messages(&app, area.x, area.y).is_empty());
    }

    // With a question open, which only the keyboard answers.
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_backups(&mut app);
    apply_all(&mut app, AppMessage::BackupRequestRestore);
    assert!(app.active_question().is_some());
    let _ = render_rows(&mut app, 80, 24);
    for (area, _) in rows(&app) {
        assert!(click_messages(&app, area.x, area.y).is_empty());
    }

    // Between rows and outside the list.
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_settings(&mut app);
    let screen = render_rows(&mut app, 80, 24);
    let drawn = rows(&app);
    // The last row is the key line, where a click runs the key.
    for y in 0..u16::try_from(screen.len() - 1).expect("rows") {
        if drawn
            .iter()
            .all(|(area, _)| !(area.top()..area.bottom()).contains(&y))
        {
            assert!(click_messages(&app, 10, y).is_empty(), "row {y}");
        }
    }
}

#[test]
fn a_double_click_selects_the_row_clicked_when_the_list_scrolls_under_it() {
    let mut app = app_for_tests(ShellMode::Dashboard);
    open_install_results(&mut app);
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.selected_result = Some(20);
    let _ = render_rows(&mut app, 80, 24);
    // The top row in sight, above the cursor: the list scrolls to keep the
    // clicked row in sight, so another row comes under the pointer.
    let (area, position) = rows(&app)
        .into_iter()
        .min_by_key(|(area, _)| area.y)
        .expect("rows");
    assert!(position < 20);
    click(&mut app, area.x, area.y);
    assert_eq!(app.search_pane.selected_result, Some(position));
    let _ = render_rows(&mut app, 80, 24);
    assert_ne!(
        area_of(&app, SheetTarget::Row(position)).map(|moved| moved.y),
        Some(area.y),
        "the list was expected to scroll"
    );
    click(&mut app, area.x, area.y);
    assert_eq!(app.search_pane.selected_result, Some(position));
    let id = app.search_pane.results[position].id.clone();
    assert!(app.search_pane.is_marked(&id), "{id}");
}
