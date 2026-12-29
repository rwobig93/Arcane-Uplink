//! [`HistoryClock`]: the time retention may prune by. A system clock that is
//! far ahead makes every stored row look expired, so while the clock is in
//! doubt nothing is deleted for its age.
//!
//! The clock is trusted while it advances like the time since boot and, over
//! a restart or a long sleep, by no more than [`MAX_GAP_MS`]. Anything else
//! puts it in doubt until it returns to the expected time, the system reports
//! it as synchronised, or it has run for [`WAIT_MS`] without another jump.
//! The state is stored, so a restart neither ends nor restarts the wait.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uplink_core::time::Timestamp;
use uplink_store::Store;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// Difference between the system clock and the time since boot that is still
/// an adjustment, not a jump.
const MAX_STEP_MS: i64 = HOUR_MS;

/// Longest time without the agent running that is believed without a wait. It
/// is what a wrong clock can cost at most, so it is half the shortest default
/// window counted in days.
const MAX_GAP_MS: i64 = 7 * 24 * HOUR_MS;

/// Time in doubt after which the clock is accepted.
const WAIT_MS: i64 = 24 * HOUR_MS;

/// Most that one pass adds to the wait, so that time asleep does not end it.
const MAX_WAIT_STEP_MS: i64 = 2 * HOUR_MS;

/// The system may still report the synchronisation it had before a jump.
const SYNC_SETTLE_MS: i64 = 10 * MINUTE_MS;

/// Rows this recent may come from this run, before the first pass.
const OWN_ROWS_MS: i64 = 10 * MINUTE_MS;

const SETTINGS_KEY: &str = "store.history_clock";

/// The system clock and the time since boot, read together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockReading {
    pub wall_unix_ms: i64,
    /// Counts time asleep and never jumps.
    pub boot_ms: i64,
}

impl ClockReading {
    /// Whether the system clock advanced like the time since boot from `self`
    /// to `later`.
    fn runs_steadily_to(self, later: Self) -> bool {
        let wall = later.wall_unix_ms.saturating_sub(self.wall_unix_ms);
        let boot = later.boot_ms.saturating_sub(self.boot_ms);
        wall.saturating_sub(boot).saturating_abs() <= MAX_STEP_MS
    }
}

#[async_trait]
pub trait ClockSource: Send + Sync {
    fn read(&self) -> ClockReading;

    /// Whether the system clock is synchronised, `None` when unknown.
    async fn synchronised(&self) -> Option<bool>;
}

pub struct SystemClock;

#[async_trait]
impl ClockSource for SystemClock {
    fn read(&self) -> ClockReading {
        ClockReading {
            wall_unix_ms: uplink_core::time::now_unix_ms(),
            boot_ms: Self::boot_ms(),
        }
    }

    /// Asks `timedated`, which passes on the kernel's state. The service unit
    /// denies `adjtimex` to the agent itself (`ProtectClock=`).
    #[cfg(target_os = "linux")]
    async fn synchronised(&self) -> Option<bool> {
        const NAME: &str = "org.freedesktop.timedate1";
        let ask = async {
            zbus::Connection::system()
                .await?
                .call_method(
                    Some(NAME),
                    "/org/freedesktop/timedate1",
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &(NAME, "NTPSynchronized"),
                )
                .await?
                .body()
                .deserialize::<zbus::OwnedVariant>()
        };
        match tokio::time::timeout(std::time::Duration::from_secs(5), ask).await {
            Ok(Ok(value)) => bool::try_from(value).ok(),
            Ok(Err(err)) => {
                tracing::debug!(%err, "clock synchronisation state not read");
                None
            }
            Err(_) => None,
        }
    }

    /// Windows has no documented call that reports it.
    #[cfg(not(target_os = "linux"))]
    async fn synchronised(&self) -> Option<bool> {
        None
    }
}

impl SystemClock {
    #[cfg(target_os = "linux")]
    fn boot_ms() -> i64 {
        use nix::time::{clock_gettime, ClockId};
        // Linux has had this clock since 2.6.39, so the call cannot fail.
        clock_gettime(ClockId::CLOCK_BOOTTIME)
            .map(|at| at.tv_sec() * 1_000 + at.tv_nsec() / 1_000_000)
            .unwrap_or_default()
    }

    #[cfg(windows)]
    fn boot_ms() -> i64 {
        // SAFETY: takes no arguments and only reads a counter.
        let ms = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        i64::try_from(ms).unwrap_or(i64::MAX)
    }
}

/// The state kept over a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// The latest trusted time; equal to `seen_unix_ms` unless in doubt.
    trusted_unix_ms: Option<i64>,
    seen_unix_ms: i64,
    waited_ms: i64,
}

#[derive(Debug, Clone, Copy)]
struct Trusted {
    wall_unix_ms: i64,
    /// `None` when an earlier run took the reading.
    boot_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
struct State {
    trusted: Option<Trusted>,
    last: ClockReading,
    waited_ms: i64,
    in_doubt: bool,
}

pub struct HistoryClock {
    source: Arc<dyn ClockSource>,
    started: ClockReading,
    state: Option<State>,
}

impl HistoryClock {
    /// Create it before this run writes rows: the first pass compares the
    /// clock with the rows that were stored by then.
    pub fn new(source: Arc<dyn ClockSource>) -> Self {
        let started = source.read();
        Self {
            source,
            started,
            state: None,
        }
    }

    /// The time every pruner of one pass must use: now, or the epoch while the
    /// clock is in doubt, which no row is older than. Limits on size and row
    /// count do not depend on it.
    pub async fn prune_time(&mut self, store: &Store) -> Timestamp {
        let now = self.source.read();
        let mut state = match self.state {
            Some(state) => state,
            None => Self::restore(self.started, store),
        };
        let trusted = self.observe(&mut state, now).await;
        if trusted {
            state.trusted = Some(Trusted::at(now));
            state.waited_ms = 0;
        }
        state.last = now;
        if state.in_doubt == trusted {
            state.in_doubt = !trusted;
            match trusted {
                true => tracing::info!("the system clock is trusted again, old history is pruned"),
                false => tracing::warn!(
                    "the system clock jumped or is far past the newest history, no history is pruned by age until it is confirmed"
                ),
            }
        }
        self.state = Some(state);
        let saved = Saved {
            trusted_unix_ms: state.trusted.map(|trusted| trusted.wall_unix_ms),
            seen_unix_ms: now.wall_unix_ms,
            waited_ms: state.waited_ms,
        };
        if let Err(err) = store
            .settings()
            .set_json(SETTINGS_KEY, &saved, now.wall_unix_ms)
            .await
        {
            tracing::warn!(%err, "the state of the history clock was not saved");
        }
        match trusted {
            true => Timestamp::from_unix_timestamp_nanos(i128::from(now.wall_unix_ms) * 1_000_000)
                .unwrap_or(Timestamp::UNIX_EPOCH),
            false => Timestamp::UNIX_EPOCH,
        }
    }

    /// Whether the clock can be trusted at `now`. Counts the wait.
    async fn observe(&self, state: &mut State, now: ClockReading) -> bool {
        if state.trusted.is_some_and(|trusted| trusted.leads_to(now)) {
            return true;
        }
        state.waited_ms = match state.last.runs_steadily_to(now) {
            true => {
                let ran = now.boot_ms.saturating_sub(state.last.boot_ms);
                state
                    .waited_ms
                    .saturating_add(ran.clamp(0, MAX_WAIT_STEP_MS))
            }
            false => 0,
        };
        state.waited_ms >= WAIT_MS
            || (state.waited_ms >= SYNC_SETTLE_MS && self.source.synchronised().await == Some(true))
    }

    /// The state an earlier run left, or one that starts at the newest stored
    /// row. A state that cannot be read leaves the clock in doubt.
    fn restore(started: ClockReading, store: &Store) -> State {
        let mut state = State {
            trusted: None,
            last: started,
            waited_ms: 0,
            in_doubt: false,
        };
        // A clock that was fine at the start is held to the time since boot
        // from there on.
        let from_earlier_run =
            |wall_unix_ms| match gap_is_plausible(wall_unix_ms, started.wall_unix_ms) {
                true => Trusted::at(started),
                false => Trusted {
                    wall_unix_ms,
                    boot_ms: None,
                },
            };
        match store.settings().get_json::<Saved>(SETTINGS_KEY) {
            Ok(Some(saved)) => {
                let doubted = saved.trusted_unix_ms != Some(saved.seen_unix_ms);
                let continues = gap_is_plausible(saved.seen_unix_ms, started.wall_unix_ms);
                if continues {
                    state.waited_ms = saved.waited_ms;
                }
                // A clock that was in doubt and simply went on still is, even
                // when it is close enough to the last trusted time.
                if !(doubted && continues) {
                    state.trusted = saved.trusted_unix_ms.map(from_earlier_run);
                }
            }
            Ok(None) => match store.newest_row_until(started.wall_unix_ms - OWN_ROWS_MS) {
                // Without older rows there is nothing a wrong clock can delete.
                Ok(newest) => {
                    state.trusted = Some(from_earlier_run(newest.unwrap_or(started.wall_unix_ms)));
                }
                Err(err) => tracing::warn!(%err, "the newest history was not read"),
            },
            Err(err) => tracing::warn!(%err, "the state of the history clock was not read"),
        }
        state
    }
}

impl Trusted {
    fn at(reading: ClockReading) -> Self {
        Self {
            wall_unix_ms: reading.wall_unix_ms,
            boot_ms: Some(reading.boot_ms),
        }
    }

    fn leads_to(self, now: ClockReading) -> bool {
        gap_is_plausible(self.wall_unix_ms, now.wall_unix_ms)
            && self.boot_ms.is_none_or(|boot_ms| {
                ClockReading {
                    wall_unix_ms: self.wall_unix_ms,
                    boot_ms,
                }
                .runs_steadily_to(now)
            })
    }
}

fn gap_is_plausible(from_unix_ms: i64, to_unix_ms: i64) -> bool {
    (-MAX_STEP_MS..=MAX_GAP_MS).contains(&to_unix_ms.saturating_sub(from_unix_ms))
}

#[cfg(test)]
pub(super) mod test_support {
    use parking_lot::Mutex;

    use super::*;

    /// A clock that only moves when told to.
    pub struct FakeClock(Mutex<(ClockReading, Option<bool>)>);

    impl FakeClock {
        pub fn at(wall_unix_ms: i64) -> Arc<Self> {
            let reading = ClockReading {
                wall_unix_ms,
                boot_ms: 5 * HOUR_MS,
            };
            Arc::new(Self(Mutex::new((reading, None))))
        }

        pub fn wall_unix_ms(&self) -> i64 {
            self.0.lock().0.wall_unix_ms
        }

        /// Time passes, awake or asleep.
        pub fn run(&self, ms: i64) {
            let reading = &mut self.0.lock().0;
            reading.wall_unix_ms += ms;
            reading.boot_ms += ms;
        }

        /// The system clock is set `ms` further.
        pub fn jump(&self, ms: i64) {
            self.0.lock().0.wall_unix_ms += ms;
        }

        /// The computer is off for `ms`.
        pub fn off(&self, ms: i64) {
            let reading = &mut self.0.lock().0;
            reading.wall_unix_ms += ms;
            reading.boot_ms = 0;
        }

        pub fn set_synchronised(&self, synchronised: Option<bool>) {
            self.0.lock().1 = synchronised;
        }
    }

    #[async_trait]
    impl ClockSource for FakeClock {
        fn read(&self) -> ClockReading {
            self.0.lock().0
        }

        async fn synchronised(&self) -> Option<bool> {
            self.0.lock().1
        }
    }

    /// Lets the next [`HistoryClock`] over `store` trust the real clock,
    /// however old the rows are.
    pub async fn trust_real_clock(store: &Store) {
        let now = uplink_core::time::now_unix_ms();
        let saved = Saved {
            trusted_unix_ms: Some(now),
            seen_unix_ms: now,
            waited_ms: 0,
        };
        store
            .settings()
            .set_json(SETTINGS_KEY, &saved, now)
            .await
            .expect("save");
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::FakeClock;
    use super::*;
    use crate::runtime::test_support::TempStore;

    const DAY_MS: i64 = 24 * HOUR_MS;
    const YEAR_MS: i64 = 365 * DAY_MS;
    const T0: i64 = 1_800_000_000_000;

    async fn store_event(temp: &TempStore, ts_unix_ms: i64) {
        temp.store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO events (ts_unix_ms, kind, criticality, title, summary)
                     VALUES (?1, 'k', 0, 't', 's')",
                    [ts_unix_ms],
                )
                .map(drop)
            })
            .await
            .expect("store event");
    }

    /// One pass; `true` when it may prune by age.
    async fn prunes(history: &mut HistoryClock, clock: &FakeClock, temp: &TempStore) -> bool {
        let time = history.prune_time(&temp.store).await;
        let now = i128::from(clock.wall_unix_ms()) * 1_000_000;
        assert!(time == Timestamp::UNIX_EPOCH || time.unix_timestamp_nanos() == now);
        time != Timestamp::UNIX_EPOCH
    }

    /// Hours of running, one pass each, until a pass prunes by age.
    async fn hours_until_pruned(
        history: &mut HistoryClock,
        clock: &FakeClock,
        temp: &TempStore,
    ) -> u32 {
        for hours in 0..100 {
            if prunes(history, clock, temp).await {
                return hours;
            }
            clock.run(HOUR_MS);
        }
        panic!("never pruned");
    }

    #[tokio::test]
    async fn a_clock_that_runs_steadily_is_trusted_through_sleep_and_small_steps() {
        let temp = TempStore::open().await;
        store_event(&temp, T0 - HOUR_MS).await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.run(HOUR_MS);
        clock.jump(-20 * MINUTE_MS);
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.run(3 * DAY_MS);
        assert!(prunes(&mut history, &clock, &temp).await, "asleep");
        clock.off(3 * DAY_MS);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await, "off");
    }

    #[tokio::test]
    async fn a_jump_in_either_direction_is_doubted_until_the_clock_is_back() {
        for jump in [10 * YEAR_MS, -10 * YEAR_MS, 3 * DAY_MS, 2 * HOUR_MS] {
            let temp = TempStore::open().await;
            let clock = FakeClock::at(T0);
            let mut history = HistoryClock::new(clock.clone());
            assert!(prunes(&mut history, &clock, &temp).await);
            clock.run(HOUR_MS);
            clock.jump(jump);
            for _ in 0..10 {
                assert!(!prunes(&mut history, &clock, &temp).await, "{jump}");
                clock.run(HOUR_MS);
            }
            clock.jump(-jump);
            assert!(prunes(&mut history, &clock, &temp).await, "{jump}");
        }
    }

    /// The clock may be set between the start and the first pass.
    #[tokio::test]
    async fn a_jump_before_the_first_pass_is_doubted() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        clock.jump(3 * DAY_MS);
        assert!(!prunes(&mut history, &clock, &temp).await);
    }

    #[tokio::test]
    async fn a_synchronised_clock_is_trusted_soon_after_a_jump() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.jump(10 * YEAR_MS);
        clock.set_synchronised(Some(true));
        assert!(
            !prunes(&mut history, &clock, &temp).await,
            "may be the state from before the jump"
        );
        clock.set_synchronised(Some(false));
        clock.run(HOUR_MS);
        assert!(!prunes(&mut history, &clock, &temp).await);
        clock.set_synchronised(Some(true));
        assert!(prunes(&mut history, &clock, &temp).await);
    }

    #[tokio::test]
    async fn without_a_synchronisation_state_the_wait_starts_again_with_each_jump() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.jump(YEAR_MS);
        for _ in 0..20 {
            assert!(!prunes(&mut history, &clock, &temp).await);
            clock.run(HOUR_MS);
        }
        clock.jump(YEAR_MS);
        assert_eq!(hours_until_pruned(&mut history, &clock, &temp).await, 24);
    }

    #[tokio::test]
    async fn time_asleep_does_not_end_the_wait() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.jump(YEAR_MS);
        assert!(!prunes(&mut history, &clock, &temp).await);
        clock.run(3 * DAY_MS);
        assert!(!prunes(&mut history, &clock, &temp).await);
    }

    #[tokio::test]
    async fn a_real_gap_after_a_long_shutdown_prunes_after_the_wait() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.off(60 * DAY_MS);
        let mut history = HistoryClock::new(clock.clone());
        assert_eq!(hours_until_pruned(&mut history, &clock, &temp).await, 24);

        clock.off(60 * DAY_MS);
        clock.set_synchronised(Some(true));
        let mut history = HistoryClock::new(clock.clone());
        assert_eq!(hours_until_pruned(&mut history, &clock, &temp).await, 1);
    }

    /// The rows a wrong clock stored look current to it at the next start.
    #[tokio::test]
    async fn a_restart_with_a_clock_still_wrong_goes_on_waiting() {
        for jump in [10 * YEAR_MS, 3 * DAY_MS] {
            let temp = TempStore::open().await;
            store_event(&temp, T0 - HOUR_MS).await;
            let clock = FakeClock::at(T0);
            let mut history = HistoryClock::new(clock.clone());
            assert!(prunes(&mut history, &clock, &temp).await);
            clock.jump(jump);
            for _ in 0..=10 {
                assert!(!prunes(&mut history, &clock, &temp).await);
                store_event(&temp, clock.wall_unix_ms()).await;
                clock.run(HOUR_MS);
            }
            clock.off(HOUR_MS);
            let mut history = HistoryClock::new(clock.clone());
            assert_eq!(hours_until_pruned(&mut history, &clock, &temp).await, 14);
        }
    }

    #[tokio::test]
    async fn a_clock_put_right_while_the_agent_was_off_is_trusted_at_once() {
        let temp = TempStore::open().await;
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
        clock.jump(10 * YEAR_MS);
        assert!(!prunes(&mut history, &clock, &temp).await);
        clock.jump(-10 * YEAR_MS);
        clock.off(HOUR_MS);
        let mut history = HistoryClock::new(clock.clone());
        assert!(prunes(&mut history, &clock, &temp).await);
    }

    /// The first start with a store from before the state was saved.
    #[tokio::test]
    async fn the_first_start_compares_the_clock_with_the_newest_row_that_is_not_ahead() {
        let cases: [(&[i64], bool); 7] = [
            (&[], true),
            (&[-6 * DAY_MS], true),
            (&[-20 * DAY_MS], false),
            (&[-20 * DAY_MS, 10 * YEAR_MS], false),
            (&[-HOUR_MS, 10 * YEAR_MS], true),
            (&[10 * YEAR_MS], true),
            // The start itself has already recorded something.
            (&[-20 * DAY_MS, 0], false),
        ];
        for (rows, trusted) in cases {
            let temp = TempStore::open().await;
            for offset in rows {
                store_event(&temp, T0 + offset).await;
            }
            let clock = FakeClock::at(T0);
            let mut history = HistoryClock::new(clock.clone());
            let pruned = prunes(&mut history, &clock, &temp).await;
            assert_eq!(pruned, trusted, "{rows:?}");
        }
    }

    #[tokio::test]
    async fn an_unreadable_state_leaves_the_clock_in_doubt() {
        let temp = TempStore::open().await;
        temp.store
            .settings()
            .set(SETTINGS_KEY, b"{".to_vec(), T0)
            .await
            .expect("save");
        let clock = FakeClock::at(T0);
        let mut history = HistoryClock::new(clock.clone());
        assert_eq!(hours_until_pruned(&mut history, &clock, &temp).await, 24);
    }

    #[tokio::test]
    async fn the_system_clock_reads_both_clocks() {
        let first = SystemClock.read();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let later = SystemClock.read();
        assert!(first.boot_ms > 0 && later.boot_ms > first.boot_ms);
        assert!(first.runs_steadily_to(later));
        SystemClock.synchronised().await;
    }
}
