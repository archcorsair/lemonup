//! Pausing a source that asked LemonUp to slow down: no request goes to it until the time it
//! named, in this run, the next one, another game or a `lemonup` command. The pauses live in
//! one file all games share (`lemonup_core::source_pauses`); this module reads it before a
//! request and writes it when a source names a time. A source that names no time is only
//! skipped for the rest of the run, which `SourceLimits` keeps.
//!
//! The file is used once `use_file` has named it. Until then (and in tests that don't name
//! one) nothing is paused across runs.

use std::path::PathBuf;
use std::sync::OnceLock;

use lemonup_core::SourceKind;
use lemonup_core::source_pauses::{SourcePause, read_source_pauses, update_source_pauses};
use time::{OffsetDateTime, UtcOffset};

use crate::source_error::{RateLimit, SourceError, SourceErrorKind};

#[cfg(not(test))]
static PAUSES_FILE: std::sync::RwLock<Option<PathBuf>> = std::sync::RwLock::new(None);

// Each test thread has its own, so a test that pauses a source never changes what another
// test sends.
#[cfg(test)]
thread_local! {
    static PAUSES_FILE: std::sync::RwLock<Option<PathBuf>> = const { std::sync::RwLock::new(None) };
}

#[cfg(not(test))]
fn with_file<R>(use_it: impl FnOnce(&std::sync::RwLock<Option<PathBuf>>) -> R) -> R {
    use_it(&PAUSES_FILE)
}

#[cfg(test)]
fn with_file<R>(use_it: impl FnOnce(&std::sync::RwLock<Option<PathBuf>>) -> R) -> R {
    PAUSES_FILE.with(use_it)
}

/// Keeps the pauses in `path` from now on (`ProfileRoots::source_pauses_file`).
pub(crate) fn use_file(path: PathBuf) {
    with_file(|file| {
        *file
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
    });
}

fn pauses_file() -> Option<PathBuf> {
    with_file(|file| {
        file.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    })
}

/// Whether requests to `source` go out with a GitHub token: GitHub limits those apart.
fn sends_token(source: SourceKind) -> bool {
    source == SourceKind::GitHub && crate::github::github_token_source().is_some()
}

/// When `source` may be asked again, if it is paused at `now`.
pub(crate) fn paused_until(source: SourceKind, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let path = pauses_file()?;
    read_source_pauses(&path)
        .active(source, now, sends_token(source))
        .map(|pause| pause.until)
}

/// Every paused source at `now` and when it may be asked again, in a fixed order.
pub(crate) fn all_paused(now: OffsetDateTime) -> Vec<(SourceKind, OffsetDateTime)> {
    let Some(path) = pauses_file() else {
        return Vec::new();
    };
    let pauses = read_source_pauses(&path);
    let mut paused: Vec<_> = [
        SourceKind::GitHub,
        SourceKind::Wago,
        SourceKind::WowInterface,
        SourceKind::Tukui,
    ]
    .into_iter()
    .filter_map(|source| {
        pauses
            .active(source, now, sends_token(source))
            .map(|pause| (source, pause.until))
    })
    .collect();
    paused.sort_by_key(|(source, _)| source_order(*source));
    paused
}

/// Before a request to `source`: the error to give instead of asking, while it is paused.
pub(crate) fn guard(source: SourceKind) -> Result<(), SourceError> {
    match paused_until(source, OffsetDateTime::now_utc()) {
        Some(until) => Err(SourceError::paused(source, Some(until))),
        None => Ok(()),
    }
}

/// After `error` came back from `source`: when the source asked LemonUp to slow down and named
/// a time, keeps it, so nothing asks again before then. A file that can't be written only
/// costs the pause after this run.
pub(crate) fn note(source: SourceKind, error: &SourceError) {
    if error.kind != SourceErrorKind::SlowDown || error.skipped {
        return;
    }
    let (Some(path), Some(until)) = (pauses_file(), error.retry_at) else {
        return;
    };
    let pause = SourcePause {
        until,
        with_token: sends_token(source),
    };
    let noted = update_source_pauses(&path, |pauses| {
        pauses.record(source, pause, OffsetDateTime::now_utc());
        true
    });
    if let Err(error) = noted {
        tracing::debug!(%error, "couldn't save a source's pause");
    }
}

/// Ends the pause of `source`, when a new GitHub token gets its own limit.
pub(crate) fn clear(source: SourceKind) {
    let Some(path) = pauses_file() else {
        return;
    };
    if let Err(error) = update_source_pauses(&path, |pauses| pauses.clear(source)) {
        tracing::debug!(%error, "couldn't end a source's pause");
    }
}

static LOCAL_OFFSET: OnceLock<Option<UtcOffset>> = OnceLock::new();

/// Reads the local time zone. Called before any other thread starts: on Linux it can't be
/// read after that.
pub(crate) fn read_local_offset() {
    LOCAL_OFFSET.get_or_init(|| UtcOffset::current_local_offset().ok());
}

fn local_offset() -> Option<UtcOffset> {
    *LOCAL_OFFSET.get_or_init(|| UtcOffset::current_local_offset().ok())
}

/// `at`, rounded up to the next whole minute, so `until 14:32` is never before the pause ends.
fn minute_up(at: OffsetDateTime) -> OffsetDateTime {
    let whole = at.replace_second(0).and_then(|at| at.replace_nanosecond(0));
    match whole {
        Ok(whole) if whole < at => whole + time::Duration::minutes(1),
        _ => at,
    }
}

/// `until 14:32 (23 min)` in the local time zone, or `for 23 min` where the time zone can't
/// be read.
pub(crate) fn until_text(until: OffsetDateTime, now: OffsetDateTime) -> String {
    until_text_in(until, now, local_offset())
}

pub(crate) fn until_text_in(
    until: OffsetDateTime,
    now: OffsetDateTime,
    offset: Option<UtcOffset>,
) -> String {
    let left = wait_text(until, now);
    match offset {
        Some(offset) => {
            let at = minute_up(until).to_offset(offset);
            format!("until {:02}:{:02} ({left})", at.hour(), at.minute())
        }
        None => format!("for {left}"),
    }
}

/// `until 14:32` in the local time zone, or `for 23 min` where the time zone can't be read.
pub(crate) fn until_clock(until: OffsetDateTime, now: OffsetDateTime) -> String {
    until_clock_in(until, now, local_offset())
}

pub(crate) fn until_clock_in(
    until: OffsetDateTime,
    now: OffsetDateTime,
    offset: Option<UtcOffset>,
) -> String {
    match offset {
        Some(offset) => {
            let at = minute_up(until).to_offset(offset);
            format!("until {:02}:{:02}", at.hour(), at.minute())
        }
        None => format!("for {}", wait_text(until, now)),
    }
}

/// What a result says when `name` (a source) asked LemonUp to slow down, as of `now`:
/// `Skipped: GitHub is rate limited until 14:32 (23 min).` for an addon LemonUp didn't ask,
/// `GitHub is rate limited until 14:32 (23 min).` for the one that was told. Without a time
/// it says to try again in a few minutes, and once the time has passed, to try again now.
pub(crate) fn rate_limit_note(name: &str, limit: RateLimit, now: OffsetDateTime) -> String {
    let skipped = if limit.skipped { "Skipped: " } else { "" };
    match limit.retry_at {
        Some(until) if until > now => {
            format!(
                "{skipped}{name} is rate limited {}.",
                until_text(until, now)
            )
        }
        Some(_) => format!("{skipped}{name} asked LemonUp to slow down. Try again now."),
        None => format!("{skipped}{name} asked LemonUp to slow down. Try again in a few minutes."),
    }
}

/// The sources of `limits` that asked LemonUp to slow down during a run: how many addons it
/// skipped, how many hit the limit in all, and the latest time named, in a fixed order.
pub(crate) fn rate_limited_sources(
    limits: impl IntoIterator<Item = (SourceKind, RateLimit)>,
) -> Vec<LimitedSource> {
    let mut sources: Vec<LimitedSource> = Vec::new();
    for (source, limit) in limits {
        let index = match sources.iter().position(|kept| kept.source == source) {
            Some(index) => index,
            None => {
                sources.push(LimitedSource {
                    source,
                    retry_at: None,
                    skipped: 0,
                    addons: 0,
                });
                sources.len() - 1
            }
        };
        let kept = &mut sources[index];
        kept.addons += 1;
        kept.skipped += usize::from(limit.skipped);
        if let Some(retry_at) = limit.retry_at
            && kept.retry_at.is_none_or(|known| known < retry_at)
        {
            kept.retry_at = Some(retry_at);
        }
    }
    sources.sort_by_key(|limited| source_order(limited.source));
    sources
}

/// One source that asked LemonUp to slow down during a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LimitedSource {
    pub(crate) source: SourceKind,
    /// The latest time it named, if any.
    pub(crate) retry_at: Option<OffsetDateTime>,
    /// The addons LemonUp didn't ask it about.
    pub(crate) skipped: usize,
    /// Every addon the limit stopped, the skipped ones included.
    pub(crate) addons: usize,
}

fn source_order(source: SourceKind) -> usize {
    match source {
        SourceKind::GitHub => 0,
        SourceKind::Wago => 1,
        SourceKind::WowInterface => 2,
        SourceKind::Tukui => 3,
        SourceKind::Manual => 4,
    }
}

/// The wait left, rounded up to the minute: `1 min`, `23 min`, `1 h`, `2 h 5 min`.
fn wait_text(until: OffsetDateTime, now: OffsetDateTime) -> String {
    let seconds = (until - now).whole_seconds().max(0);
    let minutes = ((seconds + 59) / 60).max(1);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    fn at(unix: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(unix).expect("valid time")
    }

    #[test]
    fn the_wait_reads_in_local_time_with_the_minutes_left() {
        // 1_700_000_000 is 22:13:20 UTC, so the pause ends at 22:36:20: the clock rounds up,
        // never saying a time the pause still holds at.
        let now = at(1_700_000_000);
        let until = now + Duration::minutes(23);
        assert_eq!(
            until_text_in(until, now, Some(UtcOffset::UTC)),
            "until 22:37 (23 min)"
        );
        assert_eq!(
            until_text_in(at(1_700_001_360), at(1_700_000_000), Some(UtcOffset::UTC)),
            "until 22:36 (23 min)"
        );
        let pacific = UtcOffset::from_hms(-7, 0, 0).expect("offset");
        assert_eq!(
            until_text_in(until, now, Some(pacific)),
            "until 15:37 (23 min)"
        );
        assert_eq!(until_text_in(until, now, None), "for 23 min");
    }

    #[test]
    fn a_note_says_whether_the_addon_was_skipped_and_until_when() {
        let now = at(1_700_000_000);
        let limit = |retry_at, skipped| RateLimit { retry_at, skipped };
        let soon = Some(now + Duration::minutes(23));
        let note = |limit| rate_limit_note("GitHub", limit, now);
        assert!(
            note(limit(soon, true)).starts_with("Skipped: GitHub is rate limited until "),
            "{}",
            note(limit(soon, true))
        );
        assert!(note(limit(soon, true)).ends_with("(23 min)."));
        assert!(note(limit(soon, false)).starts_with("GitHub is rate limited until "));
        assert_eq!(
            note(limit(None, true)),
            "Skipped: GitHub asked LemonUp to slow down. Try again in a few minutes."
        );
        assert_eq!(
            note(limit(Some(now - Duration::minutes(1)), false)),
            "GitHub asked LemonUp to slow down. Try again now."
        );
    }

    #[test]
    fn limited_sources_count_their_addons_and_keep_the_latest_time() {
        let now = at(1_700_000_000);
        let early = Some(now + Duration::minutes(5));
        let late = Some(now + Duration::minutes(9));
        let limit = |retry_at, skipped| RateLimit { retry_at, skipped };
        let sources = rate_limited_sources([
            (SourceKind::Wago, limit(None, false)),
            (SourceKind::GitHub, limit(early, false)),
            (SourceKind::GitHub, limit(late, true)),
            (SourceKind::GitHub, limit(None, true)),
        ]);
        assert_eq!(
            sources,
            vec![
                LimitedSource {
                    source: SourceKind::GitHub,
                    retry_at: late,
                    skipped: 2,
                    addons: 3,
                },
                LimitedSource {
                    source: SourceKind::Wago,
                    retry_at: None,
                    skipped: 0,
                    addons: 1,
                },
            ]
        );
    }

    #[test]
    fn the_clock_alone_reads_until_or_for() {
        let now = at(1_700_000_000);
        let until = now + Duration::minutes(23);
        assert_eq!(
            until_clock_in(until, now, Some(UtcOffset::UTC)),
            "until 22:37"
        );
        assert_eq!(until_clock_in(until, now, None), "for 23 min");
    }

    #[test]
    fn the_wait_rounds_up_to_whole_minutes() {
        let now = at(1_700_000_000);
        let wait = |seconds| wait_text(now + Duration::seconds(seconds), now);
        assert_eq!(wait(1), "1 min");
        assert_eq!(wait(0), "1 min");
        assert_eq!(wait(61), "2 min");
        assert_eq!(wait(3_600), "1 h");
        assert_eq!(wait(3_600 + 5 * 60), "1 h 5 min");
    }

    #[test]
    fn a_named_time_pauses_the_source_until_then() {
        let dir = tempfile::tempdir().expect("tempdir");
        use_file(dir.path().join("source-pauses.json"));
        assert!(guard(SourceKind::Wago).is_ok());

        let until = OffsetDateTime::now_utc() + Duration::minutes(10);
        note(
            SourceKind::Wago,
            &SourceError::slow_down("Wago.io asked LemonUp to slow down", Some(until)),
        );
        let error = guard(SourceKind::Wago).expect_err("paused");
        assert_eq!(error.kind, SourceErrorKind::SlowDown);
        assert!(error.skipped);
        assert_eq!(
            error.retry_at.map(OffsetDateTime::unix_timestamp),
            Some(until.unix_timestamp())
        );
        assert!(guard(SourceKind::GitHub).is_ok());
        assert_eq!(
            all_paused(OffsetDateTime::now_utc())
                .into_iter()
                .map(|(source, _)| source)
                .collect::<Vec<_>>(),
            vec![SourceKind::Wago]
        );

        clear(SourceKind::Wago);
        assert!(guard(SourceKind::Wago).is_ok());
    }

    #[test]
    fn no_named_time_and_skipped_requests_pause_nothing_across_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        use_file(dir.path().join("source-pauses.json"));
        note(
            SourceKind::Tukui,
            &SourceError::slow_down("TukUI asked LemonUp to slow down", None),
        );
        assert!(guard(SourceKind::Tukui).is_ok());
        // A skipped request repeats a pause; it never starts or moves one.
        let later = OffsetDateTime::now_utc() + Duration::minutes(10);
        note(
            SourceKind::Tukui,
            &SourceError::paused(SourceKind::Tukui, Some(later)),
        );
        assert!(guard(SourceKind::Tukui).is_ok());
    }

    #[test]
    fn without_a_file_nothing_is_paused() {
        let until = OffsetDateTime::now_utc() + Duration::minutes(10);
        note(
            SourceKind::Wago,
            &SourceError::slow_down("Wago.io asked LemonUp to slow down", Some(until)),
        );
        assert!(guard(SourceKind::Wago).is_ok());
        assert!(all_paused(OffsetDateTime::now_utc()).is_empty());
    }
}
