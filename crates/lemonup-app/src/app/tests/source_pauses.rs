//! A source that asked LemonUp to slow down: what the header, Details and the line a check
//! ends with say, and how a new GitHub token ends GitHub's pause. Nothing here asks a source.

use super::*;
use crate::app::render_inspect::check_failed_sentence;
use crate::app::{CheckFailure, DashboardCheckOutcome, dashboard_check_closing};
use crate::source_error::{RateLimit, SourceError};
use lemonup_core::source_pauses::read_source_pauses;

/// Uses a pauses file in `dir` and pauses GitHub for 23 minutes from `now`.
fn pause_github(dir: &tempfile::TempDir, now: OffsetDateTime) -> PathBuf {
    let file = dir.path().join("source-pauses.json");
    crate::source_pause::use_file(file.clone());
    crate::source_pause::note(
        SourceKind::GitHub,
        &SourceError::slow_down(
            "GitHub API rate limit reached",
            Some(now + Duration::minutes(23)),
        ),
    );
    file
}

#[test]
fn the_header_says_which_source_is_limited_until_its_pause_ends() {
    let dir = tempdir().expect("tempdir");
    let now = OffsetDateTime::now_utc();
    let mut app = app_for_tests(ShellMode::Dashboard);
    app.dashboard = DashboardState::from_addons(vec![AddonRecord::new(
        "Details",
        "Details",
        SourceKind::GitHub,
    )]);
    let second = |app: &App, at: OffsetDateTime| line_text(&app.dashboard_header_lines(80, at)[1]);
    assert!(!second(&app, now).contains("limited"));

    pause_github(&dir, now);
    app.forget_paused_sources();
    let row = second(&app, now);
    assert!(row.contains(" · GitHub limited "), "{row}");
    assert!(row.chars().count() <= 80, "{row}");

    // Gone once the pause is over, without reading the file again.
    let later = now + Duration::minutes(24);
    assert!(!second(&app, later).contains("limited"));
}

#[test]
fn a_narrow_header_drops_the_checked_time_before_the_pause() {
    let dir = tempdir().expect("tempdir");
    let now = OffsetDateTime::now_utc();
    let mut app = app_for_tests(ShellMode::Dashboard);
    let mut checked = AddonRecord::new("WeakAuras", "WeakAuras", SourceKind::GitHub);
    checked.version = Some("5.20.4".to_string());
    checked.remote_version = Some("5.20.5".to_string());
    checked.last_checked_at = Some(now - Duration::hours(2));
    let unchecked = AddonRecord::new("BigWigs", "BigWigs", SourceKind::GitHub);
    app.dashboard = DashboardState::from_addons(vec![checked, unchecked]);
    pause_github(&dir, now);
    app.forget_paused_sources();

    let row = |width| line_text(&app.dashboard_header_lines(width, now)[1]);
    let narrow = row(80);
    assert!(narrow.contains("1 not checked yet"), "{narrow}");
    assert!(!narrow.contains("checked 2 hours ago"), "{narrow}");
    assert!(narrow.contains(" · GitHub limited "), "{narrow}");
    assert!(!narrow.contains('…'), "{narrow}");
    assert!(narrow.chars().count() <= 80, "{narrow}");
    // With room for both, both show.
    let wide = row(160);
    assert!(
        wide.contains("checked 2 hours ago · GitHub limited "),
        "{wide}"
    );
    // Still too wide: the pause keeps its name and loses its time.
    let row = row(70);
    assert!(row.trim_end().ends_with(" · GitHub limited"), "{row}");
}

#[test]
fn details_stop_saying_rate_limited_once_a_new_token_ends_the_pause() {
    let dir = tempdir().expect("tempdir");
    let now = OffsetDateTime::now_utc();
    pause_github(&dir, now);
    let app = app_for_tests(ShellMode::Dashboard);
    let limit = Some(RateLimit {
        retry_at: Some(now + Duration::minutes(23)),
        skipped: true,
    });
    assert_eq!(
        app.rate_limit_holding(SourceKind::GitHub, limit, now),
        limit
    );
    // Another source isn't paused.
    assert_eq!(app.rate_limit_holding(SourceKind::Wago, limit, now), None);

    let mut with_token = app.config_pane.draft.clone();
    with_token.github_token = Some("ghp_new_token".to_string());
    let mut app = app;
    app.apply(AppAction::SetPersistedConfig(with_token));
    assert_eq!(app.rate_limit_holding(SourceKind::GitHub, limit, now), None);
}

#[test]
fn removing_the_github_token_ends_githubs_pause_too() {
    let dir = tempdir().expect("tempdir");
    let mut app = app_for_tests(ShellMode::Dashboard);
    let mut with_token = app.config_pane.draft.clone();
    with_token.github_token = Some("ghp_saved_token".to_string());
    app.apply(AppAction::SetPersistedConfig(with_token.clone()));
    // Paused while the saved token was sent.
    let file = pause_github(&dir, OffsetDateTime::now_utc());
    assert!(
        read_source_pauses(&file)
            .pauses
            .contains_key(&SourceKind::GitHub)
    );

    // Without it, requests go out with GITHUB_TOKEN or none, which have their own limits.
    let mut without = with_token;
    without.github_token = None;
    app.apply(AppAction::SetPersistedConfig(without));
    assert!(
        !read_source_pauses(&file)
            .pauses
            .contains_key(&SourceKind::GitHub)
    );
}

#[test]
fn a_new_github_token_ends_githubs_pause() {
    let dir = tempdir().expect("tempdir");
    let file = pause_github(&dir, OffsetDateTime::now_utc());
    let mut app = app_for_tests(ShellMode::Dashboard);

    // Saving other settings leaves the pause alone.
    let config = app.config_pane.draft.clone();
    app.apply(AppAction::SetPersistedConfig(config.clone()));
    assert!(
        read_source_pauses(&file)
            .pauses
            .contains_key(&SourceKind::GitHub)
    );

    let mut with_token = config;
    with_token.github_token = Some("ghp_new_token".to_string());
    app.apply(AppAction::SetPersistedConfig(with_token));
    assert!(
        !read_source_pauses(&file)
            .pauses
            .contains_key(&SourceKind::GitHub)
    );
    crate::github::use_saved_github_token(None);
}

#[test]
fn details_says_until_when_and_offers_no_key_while_the_pause_holds() {
    let now = OffsetDateTime::now_utc();
    let limit = |minutes: i64| RateLimit {
        retry_at: Some(now + Duration::minutes(minutes)),
        skipped: true,
    };
    let sentence = check_failed_sentence(
        Some(SourceErrorKind::SlowDown),
        SourceKind::GitHub,
        None,
        Some(limit(23)),
        now,
    );
    assert_eq!(sentence.len(), 1, "{sentence:?}");
    let (text, is_key) = &sentence[0];
    assert!(!is_key);
    assert!(
        text.starts_with("Skipped: GitHub is rate limited "),
        "{text}"
    );
    assert!(text.contains("(23 min)."), "{text}");
    assert!(
        text.ends_with("Add a GitHub token in Settings to raise the limit."),
        "{text}"
    );

    // With a token, no hint to add one.
    let with_token = check_failed_sentence(
        Some(SourceErrorKind::SlowDown),
        SourceKind::GitHub,
        Some(crate::github::GithubTokenSource::Settings),
        Some(limit(23)),
        now,
    );
    assert!(!with_token[0].0.contains("token"), "{with_token:?}");

    // Once the time has passed, c checks again.
    let over = check_failed_sentence(
        Some(SourceErrorKind::SlowDown),
        SourceKind::Wago,
        None,
        Some(limit(-1)),
        now,
    );
    assert!(over.contains(&("c".to_string(), true)), "{over:?}");
}

fn failure(
    source: SourceKind,
    kind: SourceErrorKind,
    rate_limit: Option<RateLimit>,
) -> CheckFailure {
    CheckFailure {
        kind,
        source,
        detail: String::new(),
        github_token: None,
        rate_limit,
    }
}

fn outcome(live_checked: usize, failures: Vec<CheckFailure>) -> DashboardCheckOutcome {
    DashboardCheckOutcome {
        addons: Vec::new(),
        total: live_checked + failures.len(),
        targets: Vec::new(),
        live_checked,
        cached: 0,
        errors: failures.len(),
        failures,
    }
}

#[test]
fn a_check_ends_by_naming_each_source_that_asked_to_slow_down() {
    let now = OffsetDateTime::now_utc();
    let until = Some(now + Duration::minutes(23));
    let github = |skipped| {
        failure(
            SourceKind::GitHub,
            SourceErrorKind::SlowDown,
            Some(RateLimit {
                retry_at: until,
                skipped,
            }),
        )
    };
    let message = dashboard_check_closing(
        &[],
        &outcome(
            5,
            vec![
                github(false),
                github(true),
                github(true),
                failure(SourceKind::Wago, SourceErrorKind::NoConnection, None),
            ],
        ),
        now,
    );
    assert!(
        message.starts_with("Checked 5 addons · couldn't check 1: couldn't reach Wago.io · 3 on GitHub: rate limited "),
        "{message}"
    );
    assert!(message.ends_with("(23 min)"), "{message}");

    // Nothing checked, and no time named.
    let wago = failure(
        SourceKind::Wago,
        SourceErrorKind::SlowDown,
        Some(RateLimit {
            retry_at: None,
            skipped: false,
        }),
    );
    assert_eq!(
        dashboard_check_closing(&[], &outcome(0, vec![wago.clone(), wago]), now),
        "2 on Wago.io: rate limited, try again in a few minutes"
    );

    // Without a rate limit the message is as before.
    let offline = vec![failure(
        SourceKind::Wago,
        SourceErrorKind::NoConnection,
        None,
    )];
    assert_eq!(
        dashboard_check_closing(&[], &outcome(2, offline), now),
        "Checked 2 addons · couldn't check 1: couldn't reach Wago.io"
    );
}
