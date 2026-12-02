//! What Install suggests before anything is typed. The sources are never
//! asked: each test answers for them with the event the task sends.

use super::*;
use crate::app::suggestions::{SuggestionsAnswer, WagoPopular};
use crate::app::{AppTaskEvent, WowiSuggestions};
use lemonup_core::GameFlavor;
use lemonup_core::find::{TukuiPackage, WowiFile};

const ADDONS: &str = "C:\\Sandbox\\World of Warcraft\\_retail_\\Interface\\AddOns";

fn picks_list() -> Vec<lemonup_core::known_addons::KnownAddon> {
    lemonup_core::known_addons::parse_known_addons(
        r#"
[[addon]]
name = "Map Pick"
github = "MapOwner/MapPick"
github_id = 101
games = ["retail"]
pick = "A map you can read."

[[addon]]
name = "Bag Pick"
wago = "bag-pick"
wago_id = "BagPick1"
games = ["retail"]
pick = "Bags that sort themselves."

[[addon]]
name = "Trainer Pick"
wowinterface = 25031
games = ["retail"]
pick = "Shows what your trainer has."

[[addon]]
name = "ElvUI"
tukui = "elvui"
games = ["retail"]
pick = "A whole new interface."

[[addon]]
name = "Forever Pick"
github = "ForeverOwner/ForeverPick"
github_id = 102
games = ["forever"]
pick = "Only for Forever."

[[addon]]
name = "Raid Tools"
github = "RaidOwner/RaidTools"
github_id = 103
games = ["retail"]
"#,
    )
    .expect("test list parses")
}

fn wago(id: &str, name: &str, downloads: u64) -> WagoSearchResult {
    WagoSearchResult {
        id: id.to_string(),
        display_name: name.to_string(),
        summary: Some(format!("{name} does things.")),
        owner: Some("Owner".to_string()),
        authors: Vec::new(),
        website_url: Some(format!("https://addons.wago.io/addons/{id}")),
        download_count: Some(downloads),
        version: Some("1.0.0".to_string()),
    }
}

fn wowi(id: &str, title: &str, monthly: u64) -> WowiFile {
    WowiFile {
        id: id.to_string(),
        title: title.to_string(),
        version: "2.0".to_string(),
        author: Some("Author".to_string()),
        folders: Vec::new(),
        downloads: Some(monthly * 10),
        downloads_monthly: Some(monthly),
        library: false,
    }
}

fn elvui() -> TukuiPackage {
    TukuiPackage {
        id: "elvui".to_string(),
        name: "ElvUI".to_string(),
        version: "16.02".to_string(),
        web_url: "https://tukui.org/elvui".to_string(),
        author: Some("Elv".to_string()),
        directories: vec!["ElvUI".to_string()],
    }
}

/// Install with suggestions on, and the actions opening it returned
/// besides the ones it applied.
fn open_install(app: &mut App) -> Vec<AppAction> {
    let mut started = Vec::new();
    for action in app.update(AppMessage::OpenSearch(SearchPresentationMode::ComposeFirst)) {
        match action {
            AppAction::StartSuggestions { .. } => started.push(action),
            action => app.apply(action),
        }
    }
    started
}

fn suggestions_app() -> App {
    let mut app = app_for_tests(ShellMode::Dashboard);
    app.effective_addon_dir = Some(PathBuf::from(ADDONS));
    app.known_addons = picks_list();
    app.config_pane.draft.show_addon_suggestions = true;
    app
}

/// Wago.io's and WoWInterface's answer for Retail.
fn answer(wago: WagoPopular, wowi: Result<WowiSuggestions, SourceErrorKind>) -> SuggestionsAnswer {
    SuggestionsAnswer {
        // Set by `loaded` to the asking under way.
        request: 0,
        flavor: GameFlavor::Retail,
        wago,
        wowi,
        tukui: Ok(vec![elvui()]),
    }
}

/// The sources answer the asking under way.
fn loaded(app: &mut App, mut answer: SuggestionsAnswer) {
    answer.request = request(app);
    arrives(app, answer);
}

/// An answer arrives as it is, for whichever asking it says.
fn arrives(app: &mut App, answer: SuggestionsAnswer) {
    apply_all(
        app,
        AppMessage::BackgroundTask(AppTaskEvent::SuggestionsLoaded(Box::new(answer))),
    );
}

/// The asking under way.
fn request(app: &App) -> u64 {
    app.search_pane
        .suggestions
        .as_deref()
        .map_or(0, |suggestions| suggestions.request)
}

fn usual_answer() -> SuggestionsAnswer {
    answer(
        WagoPopular::Addons(vec![
            // The Wago.io Pick, with its popular-list data.
            wago("BagPick1", "Bag Pick", 5_000_000),
            wago("details", "Details", 9_000_000),
            // The GitHub Pick by name: listed once, under Picks.
            wago("map", "Map Pick", 100),
        ]),
        Ok(WowiSuggestions {
            popular: vec![
                // On Wago.io too: listed once, under Wago.io.
                wowi("1", "Details!", 900),
                wowi("2", "Pawn", 800),
                // The WoWInterface Pick: listed once, under Picks.
                wowi("25031", "Trainer Pick", 700),
            ],
            picks: vec![wowi("25031", "Trainer Pick", 700)],
        }),
    )
}

fn ids(app: &App) -> Vec<String> {
    app.search_pane
        .results
        .iter()
        .map(|result| result.id.clone())
        .collect()
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    render_rows(app, width, height).join("\n")
}

fn press(app: &mut App, code: KeyCode) {
    for message in app.messages_for_key(KeyEvent::new(code, KeyModifiers::NONE)) {
        for action in app.update(message) {
            if !matches!(action, AppAction::StartSuggestions { .. }) {
                app.apply(action);
            }
        }
    }
}

#[test]
fn with_the_setting_off_install_shows_the_examples_and_asks_nothing() {
    let mut app = suggestions_app();
    app.config_pane.draft.show_addon_suggestions = false;
    assert!(open_install(&mut app).is_empty());
    assert!(!app.search_pane.showing_suggestions);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("You can type or paste any of these"),
        "{text}"
    );
    assert!(!text.contains("Picks"), "{text}");
}

/// The links the examples show can be typed just as they are shown.
#[test]
fn every_link_the_examples_show_installs_when_typed_as_shown() {
    use crate::app::direct_install::{SearchInputIntent, classify_search_input};
    let mut app = suggestions_app();
    app.config_pane.draft.show_addon_suggestions = false;
    open_install(&mut app);
    let links: Vec<String> = app
        .search_empty_state_lines()
        .iter()
        .filter_map(|line| line.spans.last())
        .map(|span| span.content.to_string())
        .filter(|text| text.contains('/'))
        .collect();
    assert_eq!(links.len(), 3, "{links:?}");
    for link in links {
        let typed = classify_search_input(&link);
        assert!(
            matches!(
                typed,
                SearchInputIntent::Direct(_) | SearchInputIntent::WagoUrl(_)
            ),
            "{link}: {typed:?}"
        );
    }
}

#[test]
fn install_shows_the_picks_at_once_and_a_spinner_while_the_sources_answer() {
    let mut app = suggestions_app();
    let started = open_install(&mut app);
    assert_eq!(
        started,
        [AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: Some("test-wago-key".to_string()),
        }]
    );
    // This game's Picks, in the list's order; not the Forever one, and not
    // an addon that isn't a Pick.
    assert_eq!(
        ids(&app),
        [
            "known/Map Pick",
            "BagPick1",
            "known/wowinterface/25031",
            "known/tukui/elvui",
        ]
    );
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("LemonUp's Top Picks"), "{text}");
    assert!(text.contains("Loading popular addons"), "{text}");
    assert!(
        text.contains("Type a name or paste a GitHub, WoWInterface or Wago.io link."),
        "{text}"
    );
    assert!(
        !text.contains("You can type or paste any of these"),
        "{text}"
    );
    assert!(app.has_active_animation());
}

#[test]
fn the_lists_list_an_addon_once_picks_first_then_wago_then_wowinterface() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    assert_eq!(
        ids(&app),
        [
            "known/Map Pick",
            "BagPick1",
            "known/wowinterface/25031",
            "known/tukui/elvui",
            "details",
            "known/wowinterface/2",
        ]
    );
    let results = &app.search_pane.results;
    // The Wago.io Pick keeps its Pick name and takes Wago.io's numbers.
    assert_eq!(results[1].display_name, "Bag Pick");
    assert_eq!(results[1].download_count, Some(5_000_000));
    // The WoWInterface Pick and ElvUI take their versions from the sources.
    assert_eq!(results[2].version.as_deref(), Some("2.0"));
    assert_eq!(results[3].version.as_deref(), Some("16.02"));
    assert_eq!(results[3].owner.as_deref(), Some("Elv"));
    assert!(!app.has_active_animation());

    let text = screen(&mut app, 120, 40);
    assert!(!text.contains("Loading popular addons"), "{text}");
    let headings: Vec<&str> = text
        .lines()
        .map(|line| {
            line.trim_matches(|character: char| character == '│' || character.is_whitespace())
        })
        .filter(|line| {
            [
                "LemonUp's Top Picks",
                "Popular on Wago.io",
                "Popular on WoWInterface",
            ]
            .contains(line)
        })
        .collect();
    assert_eq!(
        headings,
        [
            "LemonUp's Top Picks",
            "Popular on Wago.io",
            "Popular on WoWInterface"
        ],
        "{text}"
    );
}

#[test]
fn a_source_that_failed_says_why_under_its_heading() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(
        &mut app,
        answer(
            WagoPopular::Failed(SourceErrorKind::NoConnection),
            Err(SourceErrorKind::SlowDown),
        ),
    );
    let text = screen(&mut app, 100, 30);
    assert!(text.contains("LemonUp couldn't reach Wago.io."), "{text}");
    assert!(
        text.contains("WoWInterface asked LemonUp to slow down."),
        "{text}"
    );
    // The Picks are still there.
    assert_eq!(app.search_pane.results.len(), 4);

    // Opening Install again asks again, for the failed ones.
    assert_eq!(open_install(&mut app).len(), 1);
}

#[test]
fn without_a_key_the_wago_heading_says_how_to_add_one() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    let started = open_install(&mut app);
    assert_eq!(
        started,
        [AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: None,
        }]
    );
    loaded(
        &mut app,
        answer(
            WagoPopular::NoKey,
            Ok(WowiSuggestions {
                popular: vec![wowi("2", "Pawn", 800)],
                picks: Vec::new(),
            }),
        ),
    );
    // The whole line fits at 80x24.
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Add your Wago.io key in Settings to see this list."),
        "{text}"
    );
    assert!(text.contains("Pawn"), "{text}");

    // Lists that answered aren't asked again; a key now lets Wago.io be asked.
    assert!(open_install(&mut app).is_empty());
    app.wago_api_key = Some("new-key".to_string());
    assert_eq!(open_install(&mut app).len(), 1);
}

#[test]
fn typing_searches_and_clearing_the_box_brings_the_lists_back_where_you_were() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.search_pane.selected_result, Some(2));

    press(&mut app, KeyCode::Char('p'));
    assert!(!app.search_pane.showing_suggestions);
    assert!(app.search_pane.results.is_empty());
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("Popular on"), "{text}");

    press(&mut app, KeyCode::Backspace);
    assert!(app.search_pane.showing_suggestions);
    assert_eq!(app.search_pane.results.len(), 6);
    assert_eq!(app.search_pane.selected_result, Some(2));
}

#[test]
fn an_answer_for_another_game_is_dropped() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut forever = usual_answer();
    forever.flavor = GameFlavor::Forever;
    loaded(&mut app, forever);
    assert!(app.has_active_animation());
    assert_eq!(app.search_pane.results.len(), 4);
}

#[test]
fn a_tukui_pick_tukui_doesnt_list_for_the_game_is_left_out() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut answer = usual_answer();
    answer.tukui = Ok(Vec::new());
    loaded(&mut app, answer);
    assert!(!ids(&app).contains(&"known/tukui/elvui".to_string()));
}

#[test]
fn a_picks_line_shows_under_the_list() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    // The Wago.io Pick's line and Wago.io's summary.
    assert!(text.contains("Bags that sort themselves."), "{text}");
    assert!(text.contains("Bag Pick does things."), "{text}");
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Shows what your trainer has."), "{text}");
    assert!(
        text.contains("wowinterface.com/downloads/info25031"),
        "{text}"
    );
}

#[test]
fn enter_on_a_wowinterface_pick_asks_to_install_it_from_wowinterface() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Install Trainer Pick from WoWInterface?"),
        "{text}"
    );
    assert!(
        text.contains("wowinterface.com/downloads/info25031"),
        "{text}"
    );
    // Esc goes back to the lists, on the same row.
    press(&mut app, KeyCode::Esc);
    assert!(app.search_pane.showing_suggestions);
    assert_eq!(app.search_pane.selected_result, Some(2));
}

#[test]
fn enter_on_a_wago_pick_without_a_key_asks_for_one() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Installing from Wago.io needs your Wago.io key."),
        "{text}"
    );
    assert!(text.contains("save the key"), "{text}");
    assert!(!text.contains("save the key and search"), "{text}");
}

#[test]
fn selected_picks_install_from_their_own_sources() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    for row in [1, 2, 3] {
        app.search_pane.focus = SearchFocus::Results;
        app.search_pane.selected_result = Some(row);
        press(&mut app, KeyCode::Char(' '));
    }
    let sources: Vec<&str> = app
        .search_pane
        .marks
        .items()
        .iter()
        .map(|addon| addon.source())
        .collect();
    assert_eq!(sources, ["Wago.io", "WoWInterface", "TukUI"]);
}

#[test]
fn the_lists_fit_at_80x24_and_say_how_many_rows_are_out_of_sight() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut many = usual_answer();
    many.wago = WagoPopular::Addons(
        (0..19)
            .map(|index| wago(&format!("w{index}"), &format!("Wago Addon {index}"), 1_000))
            .collect(),
    );
    loaded(&mut app, many);
    let rows = render_rows(&mut app, 80, 24);
    let text = rows.join("\n");
    assert!(text.contains("more below"), "{text}");
    // The cursor at the end keeps its row in sight.
    let last = app.search_pane.results.len() - 1;
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.selected_result = Some(last);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("more above"), "{text}");
    let name = app.search_pane.results[last].display_name.clone();
    assert!(text.contains(&name), "{name}:\n{text}");
    // And a wide window.
    let text = screen(&mut app, 160, 50);
    assert!(text.contains("Popular on WoWInterface"), "{text}");
}

#[test]
fn opening_install_again_while_it_works_shows_the_new_rows() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut answer = answer(
        WagoPopular::Failed(SourceErrorKind::NoConnection),
        Err(SourceErrorKind::NoConnection),
    );
    // TukUI doesn't list ElvUI: three rows.
    answer.tukui = Ok(Vec::new());
    loaded(&mut app, answer);
    assert_eq!(app.search_pane.results.len(), 3);
    // Install reopens while a Pick installs, and the sources are asked
    // again because they failed: the rows are the new Picks, all four.
    app.search_pane.install_state = SearchInstallState::Installing {
        addon_id: "BagPick1".to_string(),
        addon_name: "Bag Pick".to_string(),
    };
    assert_eq!(open_install(&mut app).len(), 1);
    app.search_pane.install_state = SearchInstallState::Idle;
    assert_eq!(app.search_pane.results.len(), 4);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("ElvUI"), "{text}");
}

#[test]
fn saving_a_key_from_a_wago_pick_asks_wago_for_its_list() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    let config = tempfile::tempdir().expect("tempdir");
    app.config_store = ConfigStore::new(config.path().join("config.toml"));
    open_install(&mut app);
    loaded(
        &mut app,
        answer(
            WagoPopular::NoKey,
            Ok(WowiSuggestions {
                popular: Vec::new(),
                picks: Vec::new(),
            }),
        ),
    );
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.key_box.is_some());
    for character in "abc".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    let actions = app.update(AppMessage::SearchSaveKey);
    assert!(
        actions.contains(&AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: Some("abc".to_string()),
        }),
        "{actions:?}"
    );
    for action in actions {
        if !matches!(action, AppAction::StartSuggestions { .. }) {
            app.apply(action);
        }
    }
    // The lists are asked for again, under the spinner.
    assert!(app.search_pane.showing_suggestions);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Loading popular addons"), "{text}");
    assert!(!text.contains("Add your Wago.io key"), "{text}");
}

#[test]
fn a_row_that_goes_away_leaves_the_cursor_on_the_row_in_its_place() {
    let mut app = suggestions_app();
    open_install(&mut app);
    // The cursor on ElvUI while the lists load.
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.search_pane.selected_result, Some(3));
    let mut answer = usual_answer();
    answer.tukui = Ok(Vec::new());
    loaded(&mut app, answer);
    assert_eq!(app.search_pane.selected_result, Some(3));
    assert_eq!(app.search_pane.results[3].id, "details");
    assert!(app.search_pane.results_focused());
}

#[test]
fn after_an_install_the_lists_come_back_on_the_row_you_installed() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.search_pane.selected_result, Some(3));
    // Down goes back into the lists, on that row.
    press(&mut app, KeyCode::Down);
    assert_eq!(app.search_pane.selected_result, Some(3));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.search_pane.selected_result, Some(1));
    // The install finished and you're back to an idle, empty box.
    let done = app.search_pane.finished(SearchInstallState::Idle);
    app.apply(AppAction::SetSearchPaneState(done));
    assert!(app.search_pane.showing_suggestions);
    assert_eq!(app.search_pane.selected_result, Some(1));
}

#[test]
fn the_spinner_stops_turning_once_install_closes() {
    let mut app = suggestions_app();
    open_install(&mut app);
    assert!(app.has_active_animation());
    apply_all(&mut app, AppMessage::DashboardCloseOverlay);
    assert!(!app.has_active_animation());
}

#[test]
fn a_selected_wowinterface_pick_installs_from_wowinterface() {
    use crate::app::install_marks::InstallRunAction;
    use crate::install_run::InstallFrom;

    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    app.search_pane.focus = SearchFocus::Results;
    for row in [2, 1] {
        app.search_pane.selected_result = Some(row);
        press(&mut app, KeyCode::Char(' '));
    }
    app.search_pane.focus = SearchFocus::Box;
    // Enter starts the run. Its downloads are not started here.
    let mut started = None;
    for message in app.messages_for_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) {
        for action in app.update(message) {
            match action {
                AppAction::InstallRun(InstallRunAction::Start { targets, .. }) => {
                    started = Some(targets);
                }
                action => app.apply(action),
            }
        }
    }
    assert!(app.search_pane.batch.is_some());
    let targets = started.expect("the run started");
    assert_eq!(
        targets
            .iter()
            .map(|target| &target.from)
            .collect::<Vec<_>>(),
        [
            &InstallFrom::Wowinterface {
                target: "25031".to_string()
            },
            &InstallFrom::Wago {
                target: "BagPick1".to_string()
            },
        ]
    );
    // Each row says where it comes from, and the words after the sources
    // start in one column whatever the sources are called.
    for target in &targets {
        apply_all(
            &mut app,
            AppMessage::BackgroundTask(AppTaskEvent::InstallRunStep(
                crate::install_run::InstallEvent::Started {
                    id: target.id.clone(),
                },
            )),
        );
    }
    for (width, height) in [(80, 24), (140, 40)] {
        let rows = render_rows(&mut app, width, height);
        let text = rows.join("\n");
        let word_at = |name: &str, source: &str| {
            let row = rows
                .iter()
                .find(|row| row.contains(name) && row.contains(source))
                .unwrap_or_else(|| panic!("no {name} row from {source}:\n{text}"));
            let at = row.rfind("Installing").expect("its word");
            row[..at].chars().count()
        };
        assert_eq!(
            word_at("Trainer Pick", "WoWInterface"),
            word_at("Bag Pick", "Wago.io"),
            "{width}x{height}:\n{text}"
        );
    }
}

/// Install with no key, the lists still loading, and a key saved from the
/// key box after typing `typed` (nothing, or a search).
fn save_a_key_while_loading(typed: &str) -> (App, Vec<AppAction>, u64) {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    let config = tempfile::tempdir().expect("tempdir");
    app.config_store = ConfigStore::new(config.path().join("config.toml"));
    open_install(&mut app);
    if typed.is_empty() {
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
    } else {
        for character in typed.chars() {
            press(&mut app, KeyCode::Char(character));
        }
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.key_box.is_some());
    for character in "abc".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    let keyless = request(&app);
    let actions = app.update(AppMessage::SearchSaveKey);
    (app, actions, keyless)
}

#[test]
fn a_key_saved_while_the_lists_load_asks_again_and_drops_the_keyless_answer() {
    for typed in ["", "zzz"] {
        let (mut app, actions, keyless) = save_a_key_while_loading(typed);
        assert!(
            actions.contains(&AppAction::StartSuggestions {
                flavor: GameFlavor::Retail,
                api_key: Some("abc".to_string()),
            }),
            "{typed:?}: {actions:?}"
        );
        for action in actions {
            if !matches!(
                action,
                AppAction::StartSuggestions { .. } | AppAction::StartWagoSearch { .. }
            ) {
                app.apply(action);
            }
        }
        // The answer to the keyless ask arrives late, and is dropped.
        let mut late = answer(
            WagoPopular::NoKey,
            Ok(WowiSuggestions {
                popular: Vec::new(),
                picks: Vec::new(),
            }),
        );
        late.request = keyless;
        arrives(&mut app, late);
        assert!(
            app.search_pane
                .suggestions
                .as_deref()
                .is_some_and(|suggestions| suggestions.loading()),
            "{typed:?}"
        );
        app.search_pane.query = TextInput::default();
        app.search_pane.in_progress = false;
        app.apply(AppAction::SetSearchPaneState(app.search_pane.clone()));
        let text = screen(&mut app, 80, 24);
        assert!(!text.contains("Add your Wago.io key"), "{typed:?}: {text}");
    }
}

#[test]
fn the_lists_have_no_downloads_column_and_the_preview_gives_the_count() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    let text = screen(&mut app, 80, 24);
    // Without the downloads column the author fits at 80x24.
    assert!(text.contains("Author"), "{text}");
    assert!(!text.contains("Downloads"), "{text}");
    assert!(!text.contains("5M"), "{text}");
    // The Wago.io Pick: its count is in the preview, from Wago.io.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("5M downloads on Wago.io"), "{text}");
    // A row without a count says nothing about downloads.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("downloads on"), "{text}");
    // The WoWInterface row gives WoWInterface's count.
    app.search_pane.selected_result = Some(5);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("downloads on WoWInterface"), "{text}");
    // Search results keep their downloads column and no preview count.
    app.search_pane.selected_result = Some(1);
    app.search_pane.showing_suggestions = false;
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("Downloads"), "{text}");
    assert!(!text.contains("downloads on"), "{text}");
}

#[test]
fn an_answer_to_an_earlier_asking_is_dropped_and_removing_the_key_asks_again() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let first = request(&app);
    // The key is removed in Settings while the lists load: opening Install
    // again asks again, without a key.
    app.wago_api_key = None;
    assert_eq!(
        open_install(&mut app),
        [AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: None,
        }]
    );
    assert_ne!(request(&app), first);
    // The first asking's answer arrives late: it says nothing about now.
    let mut late = usual_answer();
    late.request = first;
    late.wago = WagoPopular::Failed(SourceErrorKind::KeyRejected);
    arrives(&mut app, late);
    assert!(
        app.search_pane
            .suggestions
            .as_deref()
            .is_some_and(|suggestions| suggestions.loading())
    );
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("didn't accept"), "{text}");
}

#[test]
fn a_key_saved_while_another_key_is_asked_asks_again() {
    let mut app = suggestions_app();
    app.wago_api_key = Some("old-key".to_string());
    open_install(&mut app);
    let first = request(&app);
    let (pane, start) = app.with_suggestions_for_new_key(app.search_pane.clone(), "new".into());
    assert_eq!(
        start,
        Some(AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: Some("new".to_string()),
        })
    );
    assert_ne!(
        pane.suggestions
            .as_deref()
            .map(|suggestions| suggestions.request),
        Some(first)
    );
}

#[test]
fn each_addon_shows_once_even_when_its_names_differ() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut answer = usual_answer();
    answer.wago = WagoPopular::Addons(vec![
        // Wago.io's own name for the Bag Pick, which WoWInterface uses too.
        wago("BagPick1", "Bag Pick Deluxe", 5_000_000),
        wago("details", "Details", 9_000_000),
        // The same addon twice in Wago.io's list.
        wago("details", "Details", 9_000_000),
        // ElvUI, whose Pick TukUI doesn't list for this game.
        wago("elvui-wago", "ElvUI", 100),
    ]);
    answer.wowi = Ok(WowiSuggestions {
        popular: vec![wowi("7", "Bag Pick Deluxe", 900), wowi("2", "Pawn", 800)],
        picks: vec![wowi("25031", "Trainer Pick", 700)],
    });
    answer.tukui = Ok(Vec::new());
    loaded(&mut app, answer);
    assert_eq!(
        ids(&app),
        [
            "known/Map Pick",
            "BagPick1",
            "known/wowinterface/25031",
            "details",
            "elvui-wago",
            "known/wowinterface/2",
        ]
    );
}

#[test]
fn the_notes_under_the_last_row_come_into_sight_on_it() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    open_install(&mut app);
    loaded(
        &mut app,
        answer(WagoPopular::NoKey, Err(SourceErrorKind::NoConnection)),
    );
    app.search_pane.focus = SearchFocus::Results;
    app.search_pane.selected_result = Some(3);
    let text = screen(&mut app, 80, 30);
    assert!(text.contains("Add your Wago.io key in Settings"), "{text}");
    assert!(
        text.contains("LemonUp couldn't reach WoWInterface."),
        "{text}"
    );
    assert!(!text.contains(" 0 more"), "{text}");
    // Where they don't all fit, the line says more is below without a count.
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("ElvUI"), "{text}");
    assert!(!text.contains(" 0 more"), "{text}");
}

#[test]
fn an_answer_while_the_key_box_is_open_waits_for_it_to_close() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    open_install(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.key_box.is_some());
    // No spinner is on screen, so none turns.
    assert!(!app.suggestions_spinning());
    loaded(&mut app, usual_answer());
    // The rows under the key box stay as they are.
    assert_eq!(app.search_pane.results.len(), 4);
    press(&mut app, KeyCode::Esc);
    assert!(app.search_pane.showing_suggestions);
    assert_eq!(app.search_pane.results.len(), 6);
    assert_eq!(app.search_pane.selected_result, Some(1));
}

#[test]
fn spaces_in_the_box_are_nothing_to_search_for_the_key_box() {
    let mut app = suggestions_app();
    app.wago_api_key = None;
    open_install(&mut app);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.search_pane.showing_suggestions);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.search_pane.key_box.is_some());
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("Installing from Wago.io needs your Wago.io key."),
        "{text}"
    );
    assert!(!text.contains("and search"), "{text}");
}

#[test]
fn one_download_is_one_download() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut answer = usual_answer();
    answer.wago = WagoPopular::Addons(vec![wago("BagPick1", "Bag Pick", 1)]);
    loaded(&mut app, answer);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("1 download on Wago.io"), "{text}");
}

#[test]
fn a_key_changed_in_settings_while_the_lists_load_asks_again() {
    let mut app = suggestions_app();
    app.wago_api_key = Some("bad-key".to_string());
    open_install(&mut app);
    let first = request(&app);
    app.wago_api_key = Some("good-key".to_string());
    assert_eq!(
        open_install(&mut app),
        [AppAction::StartSuggestions {
            flavor: GameFlavor::Retail,
            api_key: Some("good-key".to_string()),
        }]
    );
    assert_ne!(request(&app), first);
    // The same key again asks nothing more.
    assert!(open_install(&mut app).is_empty());
}

#[test]
fn a_pick_hides_the_lists_rows_under_its_sources_own_name() {
    let mut app = suggestions_app();
    open_install(&mut app);
    let mut answer = usual_answer();
    answer.wago = WagoPopular::Addons(vec![
        // WoWInterface's and TukUI's names for two Picks.
        wago("trainer-wago", "What Trainer Has", 100),
        wago("elvui-wago", "ElvUI Interface", 100),
        wago("details", "Details", 9_000_000),
    ]);
    answer.wowi = Ok(WowiSuggestions {
        popular: Vec::new(),
        picks: vec![wowi("25031", "What Trainer Has", 700)],
    });
    let mut elv = elvui();
    elv.name = "ElvUI Interface".to_string();
    answer.tukui = Ok(vec![elv]);
    loaded(&mut app, answer);
    assert_eq!(
        ids(&app),
        [
            "known/Map Pick",
            "BagPick1",
            "known/wowinterface/25031",
            "known/tukui/elvui",
            "details",
        ]
    );
}

#[test]
fn back_from_a_search_the_cursor_finds_its_addon_where_it_moved() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(
        app.search_pane
            .selected_result()
            .map(|result| result.id.as_str()),
        Some("details")
    );
    press(&mut app, KeyCode::Char('p'));
    // A newer answer arrives during the search, with a row before Details.
    let mut newer = usual_answer();
    newer.wago = WagoPopular::Addons(vec![
        wago("BagPick1", "Bag Pick", 5_000_000),
        wago("new", "New Addon", 10),
        wago("details", "Details", 9_000_000),
    ]);
    loaded(&mut app, newer);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(
        app.search_pane
            .selected_result()
            .map(|result| result.id.as_str()),
        Some("details")
    );
}

#[test]
fn asked_again_the_cursor_stays_on_the_row_it_is_on_now() {
    let mut app = suggestions_app();
    // No Picks, so the rows go away while the sources are asked again.
    app.known_addons = Vec::new();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Up);
    let now = app
        .search_pane
        .selected_result()
        .map(|result| result.id.clone());
    // A key saved in Settings asks again.
    app.wago_api_key = Some("other-key".to_string());
    assert_eq!(open_install(&mut app).len(), 1);
    loaded(&mut app, usual_answer());
    assert_eq!(
        app.search_pane
            .selected_result()
            .map(|result| result.id.clone()),
        now
    );
}

#[test]
fn asked_twice_while_loading_the_cursor_keeps_its_row() {
    let mut app = suggestions_app();
    app.known_addons = Vec::new();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let now = app
        .search_pane
        .selected_result()
        .map(|result| result.id.clone());
    app.wago_api_key = Some("key-1".to_string());
    assert_eq!(open_install(&mut app).len(), 1);
    // Asked again before the first answer: no rows show, and the row is kept.
    app.wago_api_key = Some("key-2".to_string());
    assert_eq!(open_install(&mut app).len(), 1);
    loaded(&mut app, usual_answer());
    assert_eq!(
        app.search_pane
            .selected_result()
            .map(|result| result.id.clone()),
        now
    );
}

#[test]
fn opening_install_again_comes_back_on_the_row_you_left() {
    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Up);
    let left = app
        .search_pane
        .selected_result()
        .map(|result| result.id.clone());
    assert!(open_install(&mut app).is_empty());
    assert_eq!(
        app.search_pane
            .selected_result()
            .map(|result| result.id.clone()),
        left
    );
}

#[test]
fn the_mouse_moves_through_the_lists_and_a_second_click_selects() {
    for (width, height) in [(80, 24), (138, 36)] {
        let mut app = suggestions_app();
        open_install(&mut app);
        loaded(&mut app, usual_answer());
        super::sheet_mouse::every_row_takes_a_click(&mut app, width, height, "suggestions");
    }

    let mut app = suggestions_app();
    open_install(&mut app);
    loaded(&mut app, usual_answer());
    let _ = render_rows(&mut app, 80, 24);
    let area = |app: &App, index: usize| {
        app.sheet_targets
            .borrow()
            .hits
            .iter()
            .find(|hit| hit.target == crate::app::sheet::SheetTarget::Row(index))
            .map(|hit| hit.area)
            .expect("row in sight")
    };
    let click = |app: &mut App, at: Rect| {
        let messages = app.messages_for_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        });
        for message in messages {
            apply_all(app, message);
        }
        let _ = render_rows(app, 80, 24);
    };
    let at = area(&app, 1);
    click(&mut app, at);
    assert_eq!(app.search_pane.focus, SearchFocus::Results);
    assert_eq!(app.search_pane.selected_result, Some(1));
    click(&mut app, at);
    let id = app.search_pane.results[1].id.clone();
    assert!(app.search_pane.is_marked(&id), "{id}");
}
