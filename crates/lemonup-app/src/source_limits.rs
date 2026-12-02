//! How many requests LemonUp sends at once, in total and to each addon source, so checking
//! many addons stays polite to the sources. Each check run makes its own limits, so the caps
//! hold for one run: a check started in front never waits behind a background check of
//! another game.
//!
//! A source that asks LemonUp to slow down is not asked again for the rest of the run: the
//! addons still waiting for it are skipped. Pauses with a time the source named also hold
//! across runs (`source_pause`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use lemonup_core::SourceKind;
use time::OffsetDateTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::source_error::{SourceError, SourceErrorKind};

/// Requests out at once, across every source.
const TOTAL: usize = 6;
const GITHUB: usize = 3;
const WAGO: usize = 4;
const WOWINTERFACE: usize = 4;
const TUKUI: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct SourceLimits {
    total: Arc<Semaphore>,
    github: Arc<Semaphore>,
    wago: Arc<Semaphore>,
    wowinterface: Arc<Semaphore>,
    tukui: Arc<Semaphore>,
    /// The sources that asked to slow down during this run, and until when if they said.
    paused: Arc<Mutex<HashMap<SourceKind, Option<OffsetDateTime>>>>,
}

/// Leave to send one request: the source's permit and one of the total permits. Dropping it
/// gives both back.
#[derive(Debug)]
pub(crate) struct SourcePermit {
    _source: Option<OwnedSemaphorePermit>,
    _total: Option<OwnedSemaphorePermit>,
}

impl SourceLimits {
    pub(crate) fn new(
        total: usize,
        github: usize,
        wago: usize,
        wowinterface: usize,
        tukui: usize,
    ) -> Self {
        Self {
            total: Arc::new(Semaphore::new(total)),
            github: Arc::new(Semaphore::new(github)),
            wago: Arc::new(Semaphore::new(wago)),
            wowinterface: Arc::new(Semaphore::new(wowinterface)),
            tukui: Arc::new(Semaphore::new(tukui)),
            paused: Arc::default(),
        }
    }

    /// Fresh limits with the fixed caps, for one check run. The caps hold for that run only.
    pub(crate) fn standard() -> Self {
        Self::new(TOTAL, GITHUB, WAGO, WOWINTERFACE, TUKUI)
    }

    /// Waits for leave to send one request to `source`: the source's own permit first, then
    /// a total one, so a busy source never holds total permits another source could use.
    /// Manual addons have no source to ask and get an empty permit right away.
    pub(crate) async fn acquire(&self, source: SourceKind) -> SourcePermit {
        let semaphore = match source {
            SourceKind::Manual => {
                return SourcePermit {
                    _source: None,
                    _total: None,
                };
            }
            SourceKind::GitHub => &self.github,
            SourceKind::Wago => &self.wago,
            SourceKind::WowInterface => &self.wowinterface,
            SourceKind::Tukui => &self.tukui,
        };
        // The semaphores are never closed, so acquiring only fails in theory.
        let source_permit = Arc::clone(semaphore).acquire_owned().await.ok();
        let total_permit = Arc::clone(&self.total).acquire_owned().await.ok();
        SourcePermit {
            _source: source_permit,
            _total: total_permit,
        }
    }

    /// The error to give instead of asking `source`, when it asked LemonUp to slow down earlier
    /// in this run or in another one whose pause still holds.
    pub(crate) fn skip(&self, source: SourceKind) -> Option<SourceError> {
        if source == SourceKind::Manual {
            return None;
        }
        let in_run = self
            .paused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&source)
            .copied();
        match in_run {
            Some(until) => Some(SourceError::paused(source, until)),
            None => crate::source_pause::paused_until(source, OffsetDateTime::now_utc())
                .map(|until| SourceError::paused(source, Some(until))),
        }
    }

    /// Notes `error` from `source`: when it asked LemonUp to slow down, the rest of the run
    /// skips it.
    pub(crate) fn note(&self, source: SourceKind, error: &SourceError) {
        if error.kind != SourceErrorKind::SlowDown || source == SourceKind::Manual {
            return;
        }
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        let until = paused.entry(source).or_insert(error.retry_at);
        // The later end wins; a named time beats none.
        if let Some(retry_at) = error.retry_at
            && until.is_none_or(|kept| kept < retry_at)
        {
            *until = Some(retry_at);
        }
    }

    /// Holds off every pause of this run while the guard lives, for a test of what is known
    /// before a pause is written.
    #[cfg(test)]
    pub(crate) fn hold_pauses(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<SourceKind, Option<OffsetDateTime>>> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_permit_takes_one_of_the_source_and_one_of_the_total() {
        let limits = SourceLimits::new(2, 1, 1, 1, 1);
        let permit = limits.acquire(SourceKind::Wago).await;
        assert_eq!(limits.wago.available_permits(), 0);
        assert_eq!(limits.total.available_permits(), 1);
        assert_eq!(limits.github.available_permits(), 1);
        drop(permit);
        assert_eq!(limits.wago.available_permits(), 1);
        assert_eq!(limits.total.available_permits(), 2);

        let _manual = limits.acquire(SourceKind::Manual).await;
        assert_eq!(limits.total.available_permits(), 2);
    }

    #[test]
    fn a_source_that_asks_to_slow_down_is_skipped_for_the_rest_of_the_run() {
        let limits = SourceLimits::standard();
        assert!(limits.skip(SourceKind::GitHub).is_none());

        // Other errors change nothing.
        limits.note(
            SourceKind::GitHub,
            &SourceError::new(SourceErrorKind::NoConnection, "offline"),
        );
        assert!(limits.skip(SourceKind::GitHub).is_none());

        limits.note(
            SourceKind::GitHub,
            &SourceError::slow_down("GitHub API rate limit reached", None),
        );
        let skipped = limits.skip(SourceKind::GitHub).expect("skipped");
        assert_eq!(skipped.kind, SourceErrorKind::SlowDown);
        assert!(skipped.skipped);
        assert_eq!(skipped.retry_at, None);
        assert!(limits.skip(SourceKind::Wago).is_none());
        assert!(limits.skip(SourceKind::Manual).is_none());

        // A named time is kept, and a later one wins.
        let soon = OffsetDateTime::now_utc() + time::Duration::minutes(5);
        let later = soon + time::Duration::minutes(5);
        limits.note(
            SourceKind::GitHub,
            &SourceError::slow_down("limit", Some(later)),
        );
        limits.note(
            SourceKind::GitHub,
            &SourceError::slow_down("limit", Some(soon)),
        );
        assert_eq!(
            limits
                .skip(SourceKind::GitHub)
                .and_then(|error| error.retry_at),
            Some(later)
        );

        // Every clone of the run's limits shares what it knows.
        assert!(limits.clone().skip(SourceKind::GitHub).is_some());
        // A new run asks again.
        assert!(SourceLimits::standard().skip(SourceKind::GitHub).is_none());
    }

    #[test]
    fn the_standard_limits_have_the_fixed_caps() {
        let limits = SourceLimits::standard();
        assert_eq!(limits.total.available_permits(), TOTAL);
        assert_eq!(limits.github.available_permits(), GITHUB);
        assert_eq!(limits.wago.available_permits(), WAGO);
        assert_eq!(limits.wowinterface.available_permits(), WOWINTERFACE);
        assert_eq!(limits.tukui.available_permits(), TUKUI);
    }
}
