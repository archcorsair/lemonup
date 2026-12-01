//! Sources that asked LemonUp to slow down, and until when. Kept in one small file all games
//! share, so a restart, another game or a `lemonup` command waits too.
//!
//! The file (`source-pauses.json` in the default profile's data folder) only holds pauses
//! whose end the source named. A file that is missing or can't be read or parsed means no
//! pause: LemonUp then asks as usual and the source tells it again.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::SourceKind;
use crate::config::write_private_file;
use crate::error::Result;

/// The longest pause kept. A source that names a later time (or a clock that is far off) still
/// gets asked again after this long.
pub const LONGEST_PAUSE: Duration = Duration::hours(24);

/// One source's pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePause {
    /// When the source said LemonUp may ask again.
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
    /// Whether a GitHub token was sent when GitHub set the limit. GitHub counts requests with
    /// a token apart from those without one, so a pause only holds while the same is true.
    #[serde(default)]
    pub with_token: bool,
}

/// Every source's pause, as kept in the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePauses {
    #[serde(default)]
    pub pauses: BTreeMap<SourceKind, SourcePause>,
}

impl SourcePauses {
    /// The pause of `source` that still holds at `now`, for requests sent with a GitHub token
    /// (`with_token`) or without one. Only GitHub tells the two apart.
    pub fn active(
        &self,
        source: SourceKind,
        now: OffsetDateTime,
        with_token: bool,
    ) -> Option<SourcePause> {
        let pause = *self.pauses.get(&source)?;
        let same_token = source != SourceKind::GitHub || pause.with_token == with_token;
        (same_token && now < pause.until && pause.until - now <= LONGEST_PAUSE).then_some(pause)
    }

    /// Notes that `source` asked LemonUp to wait until `until`. A pause already there that
    /// ends later is kept. Pauses that are over by `now`, or that `active` ignores for ending
    /// more than a day out (a clock set back), are dropped.
    pub fn record(&mut self, source: SourceKind, pause: SourcePause, now: OffsetDateTime) {
        let until = pause.until.min(now + LONGEST_PAUSE);
        let pause = SourcePause { until, ..pause };
        self.pauses
            .retain(|_, kept| kept.until > now && kept.until - now <= LONGEST_PAUSE);
        match self.pauses.get(&source) {
            Some(kept) if kept.with_token == pause.with_token && kept.until >= pause.until => {}
            _ if pause.until <= now => {}
            _ => {
                self.pauses.insert(source, pause);
            }
        }
    }

    /// Ends the pause of `source`. Returns whether there was one.
    pub fn clear(&mut self, source: SourceKind) -> bool {
        self.pauses.remove(&source).is_some()
    }
}

/// The pauses in `path`; none when the file is missing or can't be read or parsed.
pub fn read_source_pauses(path: &Path) -> SourcePauses {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Replaces `path` with `pauses` in one step.
pub fn write_source_pauses(path: &Path, pauses: &SourcePauses) -> Result<()> {
    let mut json = serde_json::to_string_pretty(pauses)?;
    json.push('\n');
    write_private_file(path, &json)
}

/// Changes the pauses in `path` with `change`, which returns whether it changed anything, and
/// writes them back when it did. One change at a time, across threads and LemonUp processes
/// (a lock file beside it), so two sources noted at once both stay.
pub fn update_source_pauses(
    path: &Path,
    change: impl FnOnce(&mut SourcePauses) -> bool,
) -> Result<bool> {
    static IN_PROCESS: Mutex<()> = Mutex::new(());
    let _in_process = IN_PROCESS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    // Where the file system has no locks, the in-process lock still holds.
    let _across_processes = lock.lock();
    let mut pauses = read_source_pauses(path);
    if !change(&mut pauses) {
        return Ok(false);
    }
    write_source_pauses(path, &pauses)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(unix: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(unix).expect("valid time")
    }

    fn pause(until: i64, with_token: bool) -> SourcePause {
        SourcePause {
            until: at(until),
            with_token,
        }
    }

    #[test]
    fn a_pause_holds_until_its_end() {
        let mut pauses = SourcePauses::default();
        pauses.record(SourceKind::Wago, pause(2_000, false), at(1_000));
        assert_eq!(
            pauses.active(SourceKind::Wago, at(1_999), false),
            Some(pause(2_000, false))
        );
        assert_eq!(pauses.active(SourceKind::Wago, at(2_000), false), None);
        assert_eq!(pauses.active(SourceKind::Tukui, at(1_500), false), None);
    }

    #[test]
    fn a_github_pause_holds_only_with_the_same_kind_of_request() {
        let mut pauses = SourcePauses::default();
        pauses.record(SourceKind::GitHub, pause(2_000, false), at(1_000));
        assert!(
            pauses
                .active(SourceKind::GitHub, at(1_500), false)
                .is_some()
        );
        // A token gets its own, higher limit.
        assert!(pauses.active(SourceKind::GitHub, at(1_500), true).is_none());
        // Other sources have no token to tell apart.
        pauses.record(SourceKind::Wago, pause(2_000, false), at(1_000));
        assert!(pauses.active(SourceKind::Wago, at(1_500), true).is_some());
    }

    #[test]
    fn a_later_end_wins_and_ended_pauses_are_dropped() {
        let mut pauses = SourcePauses::default();
        pauses.record(SourceKind::GitHub, pause(3_000, false), at(1_000));
        pauses.record(SourceKind::GitHub, pause(2_000, false), at(1_000));
        assert_eq!(pauses.pauses[&SourceKind::GitHub].until, at(3_000));
        pauses.record(SourceKind::Wago, pause(1_200, false), at(1_000));
        pauses.record(SourceKind::Tukui, pause(5_000, false), at(1_300));
        assert!(!pauses.pauses.contains_key(&SourceKind::Wago));
        // A pause already over is not kept.
        pauses.record(SourceKind::WowInterface, pause(1_000, false), at(1_300));
        assert!(!pauses.pauses.contains_key(&SourceKind::WowInterface));
    }

    #[test]
    fn a_pause_is_never_longer_than_a_day() {
        let mut pauses = SourcePauses::default();
        let now = at(1_000);
        pauses.record(SourceKind::GitHub, pause(10_000_000, false), now);
        assert_eq!(
            pauses.pauses[&SourceKind::GitHub].until,
            now + LONGEST_PAUSE
        );
        // A file written with a later end (a clock set back) doesn't hold past a day.
        let far = SourcePauses {
            pauses: BTreeMap::from([(SourceKind::Wago, pause(10_000_000, false))]),
        };
        assert!(far.active(SourceKind::Wago, now, false).is_none());
        // Nor does it keep a new, shorter pause from being noted.
        let mut far = far;
        far.record(SourceKind::Wago, pause(2_000, false), now);
        assert_eq!(
            far.active(SourceKind::Wago, now, false),
            Some(pause(2_000, false))
        );
    }

    #[test]
    fn clearing_ends_a_pause() {
        let mut pauses = SourcePauses::default();
        pauses.record(SourceKind::GitHub, pause(2_000, true), at(1_000));
        assert!(pauses.clear(SourceKind::GitHub));
        assert!(!pauses.clear(SourceKind::GitHub));
        assert!(pauses.active(SourceKind::GitHub, at(1_500), true).is_none());
    }

    #[test]
    fn pauses_noted_at_once_all_stay() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("source-pauses.json");
        let sources = [
            SourceKind::GitHub,
            SourceKind::Wago,
            SourceKind::Tukui,
            SourceKind::WowInterface,
        ];
        let now = OffsetDateTime::now_utc();
        std::thread::scope(|scope| {
            for source in sources {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..20 {
                        update_source_pauses(path, |pauses| {
                            let until = now + Duration::minutes(5);
                            pauses.record(
                                source,
                                SourcePause {
                                    until,
                                    with_token: false,
                                },
                                now,
                            );
                            true
                        })
                        .expect("update");
                    }
                });
            }
        });
        let kept = read_source_pauses(&path);
        for source in sources {
            assert!(kept.pauses.contains_key(&source), "{source:?} lost");
        }
        // Nothing changed: nothing written.
        let changed = update_source_pauses(&path, |_| false).expect("update");
        assert!(!changed);
    }

    #[test]
    fn the_file_round_trips_and_a_bad_one_means_no_pause() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("source-pauses.json");
        assert_eq!(read_source_pauses(&path), SourcePauses::default());

        let mut pauses = SourcePauses::default();
        pauses.record(SourceKind::GitHub, pause(2_000, true), at(1_000));
        write_source_pauses(&path, &pauses).expect("write");
        assert_eq!(read_source_pauses(&path), pauses);

        fs::write(&path, "not json").expect("write garbage");
        assert_eq!(read_source_pauses(&path), SourcePauses::default());
    }
}
