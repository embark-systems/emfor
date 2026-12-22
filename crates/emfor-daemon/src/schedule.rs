//! One tokio task per backend: wait, check, feed the state machine, report.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emfor_format::HealthState;
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::checker::{CheckRequest, CheckResult, Checker, run_check};
use crate::config::{Backend, Settings};
use crate::peers::{BackendDown, BackendResult, Outcome, PeerHooks, PeerOut, Recheck};
use crate::quorum::Votes;
use crate::state::{BackendHealth, Thresholds, Transition, next_latency};
use crate::writer::WriterMsg;

/// Which kind of result one check had, for the check counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Up,
    Down,
    Error,
}

impl CheckOutcome {
    pub fn of(result: &CheckResult) -> CheckOutcome {
        match result {
            CheckResult::Up => CheckOutcome::Up,
            CheckResult::Down(_) => CheckOutcome::Down,
            CheckResult::Error(_) => CheckOutcome::Error,
        }
    }
}

/// Result of one finished check, sent to the store writer.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendUpdate {
    pub service: Arc<str>,
    /// Generation of the check task that sent it, unique to that task; the
    /// writer drops updates of any task but the backend's current one.
    pub generation: u64,
    pub backend_id: String,
    pub state: HealthState,
    /// Unix milliseconds when the check finished.
    pub checked_at: u64,
    pub reason: Option<String>,
    pub transition: Option<Transition>,
    pub outcome: CheckOutcome,
    /// Smoothed up-check latency in microseconds (see [`next_latency`]).
    pub latency_us: Option<u64>,
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Longest wait between checks while a backend's state is still unknown.
pub const FAST_INTERVAL: Duration = Duration::from_millis(200);

/// `min(interval, 200ms)`: the pace while a backend's state is unknown, so
/// that after a start it is known within a few hundred milliseconds rather
/// than `rise × interval`.
pub fn fast_interval(interval: Duration) -> Duration {
    interval.min(FAST_INTERVAL)
}

/// Delay before a backend's first check: uniform in `[0, fast_interval)`.
pub fn first_delay(interval: Duration, rng: &mut impl RngExt) -> Duration {
    fast_interval(interval).mul_f64(rng.random_range(0.0..1.0))
}

/// Whether the wait after a check, given the state it left the backend in,
/// is the fast one ([`fast_interval`]) rather than `interval ± jitter`: while
/// the state is unknown and the check said something about the backend
/// (`up` or `down`), for at most `rise + fall` waits in a row. An `error` is
/// a local problem (a plugin not running yet), which checking faster would
/// not fix. The cap stops results that never reach `rise` or `fall` (up,
/// down, down, up, ... with rise 2 and fall 3) from keeping the fast pace
/// for good; any sequence that does reach one gets there within `rise +
/// fall` checks. `fast_waits` counts the fast waits and starts over once
/// the state is known.
pub fn take_fast_wait(
    state: HealthState,
    result: &CheckResult,
    s: &Settings,
    fast_waits: &mut u32,
) -> bool {
    if state != HealthState::Unknown {
        *fast_waits = 0;
        return false;
    }
    if matches!(result, CheckResult::Error(_)) || *fast_waits >= s.rise.saturating_add(s.fall) {
        return false;
    }
    *fast_waits += 1;
    true
}

/// Wait between the end of one check and the start of the next:
/// `interval` adjusted by a uniform offset within `±jitter × interval`.
pub fn next_wait(interval: Duration, jitter: f64, rng: &mut impl RngExt) -> Duration {
    if jitter <= 0.0 {
        return interval;
    }
    interval.mul_f64(1.0 + rng.random_range(-jitter..=jitter))
}

/// Whether a peer's `down` report starts a fast recheck run: the backend is
/// healthy here, no run is in progress, and the last run ended more than
/// `fall × interval` ago.
pub fn starts_fast_run(
    state: HealthState,
    in_run: bool,
    last_run_end: Option<Instant>,
    now: Instant,
    s: &Settings,
) -> bool {
    state == HealthState::Healthy
        && !in_run
        && last_run_end
            .is_none_or(|end| now.duration_since(end) > s.interval.saturating_mul(s.fall))
}

/// Every this many check times a daemon that is not an assigned checker of
/// a backend makes its own check, at least (spec peer-group, "Split
/// checks").
pub const OWN_CHECK_EVERY: u32 = 3;

/// What a check time of a backend in a peer group comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Make this daemon's own check.
    Check,
    /// The votes decided the result; no check.
    Decided(CheckResult),
}

/// Whether this daemon checks a backend at this check time (spec
/// peer-group, "Split checks"). `last_own_up` is `None` before the first
/// own check, `has_latency` whether the backend has a latency now, and
/// `decided_in_row` the check times decided by votes since the last own
/// check.
pub fn split(
    votes: &Votes,
    last_own_up: Option<bool>,
    has_latency: bool,
    decided_in_row: u32,
    in_fast_run: bool,
) -> Step {
    let must_check = !votes.has_checkers
        || votes.assigned
        || last_own_up != Some(true)
        || decided_in_row >= OWN_CHECK_EVERY - 1
        || in_fast_run;
    if must_check {
        return Step::Check;
    }
    match votes.decided() {
        // A backend turns healthy here only with a measured latency, or
        // `balance = "fastest"` would leave it out of the fast pool.
        Some(CheckResult::Up) if !has_latency => Step::Check,
        Some(result) => Step::Decided(result),
        None => Step::Check,
    }
}

/// The peer side of one backend task: reports in, failures out.
#[derive(Debug, Clone, Default)]
pub struct PeerLink {
    /// Woken when a peer reports this backend down.
    pub recheck: Arc<Recheck>,
    /// The peer group: where a healthy → unhealthy transition is announced
    /// and own results are sent, and the votes each check is combined
    /// with; `None` without `[peers]`.
    pub peers: Option<PeerHooks>,
}

/// The combined result of this daemon's own result `own` (spec peer-group,
/// "Region verdict and combined result"), whether it is a local failure,
/// and whether it applies (see [`crate::quorum::Combined::applies`]); when
/// this daemon is an assigned checker of the backend, its own `up` or
/// `down` result is sent to the other members.
fn combine(
    p: &PeerHooks,
    service: &Arc<str>,
    backend: &str,
    digest: &str,
    own: CheckResult,
    interval: Duration,
) -> (CheckResult, bool, bool) {
    let now = Instant::now();
    let c = p.quorum.combine(service, backend, digest, &own, now);
    p.quorum.watch(service, backend, digest, interval, now);
    let outcome = match &own {
        CheckResult::Up => Some(Outcome::Up),
        CheckResult::Down(r) => Some(Outcome::Down(r.clone())),
        CheckResult::Error(_) => None,
    };
    if c.assigned
        && let Some(outcome) = outcome
    {
        p.out.send(PeerOut::Result(BackendResult {
            service: service.clone(),
            digest: digest.to_string(),
            backend: backend.to_string(),
            outcome,
            interval,
        }));
    }
    (c.result, c.local_failure, c.applies)
}

/// The own check's reason inside a `local: <reason>` result.
fn own_reason(result: &CheckResult) -> &str {
    let reason = result.reason().unwrap_or_default();
    reason.strip_prefix("local: ").unwrap_or(reason)
}

/// Spawn the check loop of one backend as check task `generation`. Settings
/// changes that do not reset state (timing, thresholds) arrive through
/// `settings`.
///
/// The task owns the backend's health state: it starts from `unknown`, and
/// the writer's record and the live view change only by what it sends. Whoever
/// spawns it first makes the writer put the backend at `unknown` under this
/// generation (a layout naming it, or [`WriterMsg::Restarted`]), so all three
/// agree from the start.
pub fn spawn_backend(
    service: Arc<str>,
    backend: Backend,
    checker: Arc<dyn Checker>,
    generation: u64,
    settings: watch::Receiver<Settings>,
    updates: mpsc::UnboundedSender<WriterMsg>,
    peers: PeerLink,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut settings = settings;
        // False once the settings sender is gone (the task is being stopped).
        let mut settings_open = true;
        let mut rng = StdRng::from_rng(&mut rand::rng());
        let mut health = BackendHealth::new();
        // Fast waits in a row while the state is unknown (see `take_fast_wait`).
        let mut fast_waits: u32 = 0;
        let mut latency_us: Option<u64> = None;
        // Checks left in the current fast recheck run (0: no run).
        let mut fast_left: u32 = 0;
        let mut last_run_end: Option<Instant> = None;
        // Split checks: the last own result was up (`None`: no own check
        // yet), and check times decided by votes since then.
        let mut last_own_up: Option<bool> = None;
        let mut decided_in_row: u32 = 0;
        // The digest of the definition the task runs, with the timeout it
        // covers: the only part of it that changes while the task lives.
        let digest_with = |timeout| {
            let p = peers.peers.as_ref()?;
            Some((timeout, p.targets.digest_with(&service, timeout)?))
        };
        let mut known = digest_with(settings.borrow().timeout);
        let first = first_delay(settings.borrow().interval, &mut rng);
        tokio::time::sleep(first).await;
        loop {
            let mut s = *settings.borrow_and_update();
            // A service with `peers = false` behaves as without `[peers]`.
            let hooks = peers.peers.as_ref().filter(|_| s.peers);
            // The digest of the definition this round's check runs with,
            // taken with `s`: a reload during the check must not label its
            // result with the new one. A reload that changes the timeout
            // reaches the peer targets before `s`; until it is in both, the
            // digest known from before is the right one. A service the peer
            // task does not know yet has none: no kept result matches, so
            // the own result stands.
            known = digest_with(s.timeout).or(known);
            let digest = known
                .as_ref()
                .filter(|(timeout, _)| *timeout == s.timeout)
                .map_or_else(String::new, |(_, digest)| digest.clone());
            let step = match hooks {
                Some(p) => {
                    let votes = p
                        .quorum
                        .votes(&service, &backend.id, &digest, Instant::now());
                    split(
                        &votes,
                        last_own_up,
                        latency_us.is_some(),
                        decided_in_row,
                        fast_left > 0,
                    )
                }
                None => Step::Check,
            };
            // `local_failure`: an own `down` against the assigned checkers'
            // `up` votes, which starts a fast recheck run below. `applies`
            // is false for a check that adds nothing to votes already
            // counted: it moves no counter and stores nothing.
            let (result, sample_us, own_check, local_failure, applies) = match step {
                Step::Decided(result) => {
                    decided_in_row += 1;
                    if let Some(p) = hooks {
                        p.quorum.skip();
                        p.quorum.count_votes(&service, &backend.id);
                    }
                    (result, None, false, false, true)
                }
                Step::Check => {
                    let req = CheckRequest::new(service.clone(), backend.addr, s.timeout);
                    // One-time setup (an HTTP client) happens here, outside
                    // the timed part, so it does not inflate the first
                    // latency sample.
                    checker.prepare(backend.addr).await;
                    let started = Instant::now();
                    let own = run_check(checker.as_ref(), req).await;
                    let sample_us =
                        u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                    last_own_up = Some(matches!(own, CheckResult::Up));
                    decided_in_row = 0;
                    let (result, local_failure, applies) = match hooks {
                        Some(p) => combine(p, &service, &backend.id, &digest, own, s.interval),
                        None => (own, false, true),
                    };
                    (result, Some(sample_us), true, local_failure, applies)
                }
            };
            let thresholds = Thresholds {
                rise: s.rise,
                fall: s.fall,
                interval: s.interval,
            };
            let transition = if applies {
                health.apply(&result, Instant::now(), thresholds)
            } else {
                None
            };
            let reason = result.reason().map(str::to_string);
            if let (Some(sample_us), CheckResult::Up) = (sample_us, &result) {
                tracing::debug!(
                    service = %service,
                    backend = %backend.id,
                    sample_us,
                    "check of {} {} passed in {sample_us} us",
                    service, backend.id,
                );
            }
            latency_us = match sample_us {
                Some(_) if !applies => latency_us,
                Some(sample_us) => next_latency(latency_us, &result, sample_us, transition),
                // Decided by votes: no sample; turning unhealthy still clears it.
                None if transition.is_some_and(|t| t.to == HealthState::Unhealthy) => None,
                None => latency_us,
            };
            if fast_left > 0 {
                fast_left -= 1;
                if matches!(result, CheckResult::Up) || health.state == HealthState::Unhealthy {
                    fast_left = 0;
                }
                if fast_left == 0 {
                    last_run_end = Some(Instant::now());
                }
            }
            if local_failure
                && starts_fast_run(
                    health.state,
                    fast_left > 0,
                    last_run_end,
                    Instant::now(),
                    &s,
                )
            {
                tracing::info!(
                    service = %service,
                    backend = %backend.id,
                    "backend {} of {} fails here while its assigned checkers see it up ({}); checking now",
                    backend.id, service, own_reason(&result),
                );
                fast_left = s.fall;
            }
            if let Some(t) = transition {
                tracing::info!(
                    event = %"backend_state_changed",
                    service = %service,
                    backend = %backend.id,
                    from = %t.from,
                    to = %t.to,
                    reason = reason.as_deref().unwrap_or("-"),
                    "backend {} of {} changed from {} to {} ({})",
                    backend.id, service, t.from, t.to, reason.as_deref().unwrap_or("check passed"),
                );
            }
            let update = BackendUpdate {
                service: service.clone(),
                generation,
                backend_id: backend.id.clone(),
                state: health.state,
                checked_at: unix_ms(),
                reason,
                transition,
                outcome: CheckOutcome::of(&result),
                latency_us,
            };
            let announce = own_check
                && transition.is_some_and(|t| {
                    t.from == HealthState::Healthy && t.to == HealthState::Unhealthy
                });
            if announce && let Some(p) = hooks {
                p.out.send(PeerOut::Down(BackendDown {
                    service: service.clone(),
                    digest: digest.clone(),
                    backend: backend.id.clone(),
                    reason: update.reason.clone().unwrap_or_default(),
                }));
            }
            // A check that does not apply still ran, and its result went to
            // the other members: it is counted like any other check.
            let msg = if applies {
                WriterMsg::Update(update)
            } else {
                WriterMsg::Checked {
                    service: service.clone(),
                    generation,
                    backend_id: backend.id.clone(),
                    outcome: update.outcome,
                }
            };
            if updates.send(msg).is_err() {
                return; // writer gone: daemon is shutting down
            }
            let fast = fast_left > 0 || take_fast_wait(health.state, &result, &s, &mut fast_waits);
            let wait = |s: &Settings, rng: &mut StdRng| {
                if fast {
                    fast_interval(s.interval)
                } else {
                    next_wait(s.interval, s.jitter, rng)
                }
            };
            let ended = Instant::now();
            let sleep = tokio::time::sleep_until(ended + wait(&s, &mut rng));
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = &mut sleep => break,
                    // A reload that changes the timing applies to this wait
                    // too: the next check is due the new wait after this one
                    // ended (at once when that is past).
                    changed = settings.changed(), if settings_open => {
                        if changed.is_err() {
                            settings_open = false;
                            continue;
                        }
                        let new = *settings.borrow_and_update();
                        if (new.interval, new.jitter) != (s.interval, s.jitter) {
                            s = new;
                            sleep.as_mut().reset(ended + wait(&s, &mut rng));
                        }
                    }
                    _ = peers.recheck.notified() => {
                        let Some(report) = peers.recheck.take() else { continue };
                        let s = *settings.borrow();
                        if starts_fast_run(health.state, fast_left > 0, last_run_end, Instant::now(), &s) {
                            // The reason comes from another host: escape it and
                            // cut it, so it cannot forge or flood log lines.
                            let reason = peer_reason_for_log(&report.reason);
                            tracing::info!(
                                service = %service,
                                backend = %backend.id,
                                peer = %report.from,
                                "peer {} reports backend {} of {} down ({}); checking now",
                                report.from, backend.id, service, reason,
                            );
                            fast_left = s.fall;
                            break;
                        }
                        tracing::debug!(
                            service = %service,
                            backend = %backend.id,
                            peer = %report.from,
                            "peer {} reports backend {} of {} down; not rechecking now (state {}, fast run {})",
                            report.from, backend.id, service, health.state,
                            if fast_left > 0 { "in progress" } else { "recently ended" },
                        );
                    }
                }
            }
        }
    })
}

/// A failure reason received from a peer, for the log: cut to 256
/// characters and escaped, so that it cannot add log lines or fill the log.
fn peer_reason_for_log(reason: &str) -> String {
    reason
        .chars()
        .take(256)
        .collect::<String>()
        .escape_debug()
        .to_string()
}

#[cfg(test)]
mod tests {
    // spectra-scenario: peer-group / Reason with a line break
    #[test]
    fn peer_reason_is_one_bounded_line() {
        let reason = format!("line one\nline two\r\u{1b}[31m{}", "x".repeat(1000));
        let shown = super::peer_reason_for_log(&reason);
        assert!(!shown.contains(['\n', '\r', '\u{1b}']), "{shown:?}");
        assert!(shown.contains("line one\\nline two"), "{shown}");
        // 256 characters in, at most six bytes each out.
        assert!(shown.len() <= 256 * 6, "{} bytes", shown.len());
        assert_eq!(super::peer_reason_for_log("plain"), "plain");
    }

    use super::*;
    use crate::checker::CheckResult;
    use futures::future::BoxFuture;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fast waits stop after `rise + fall` in a row while unknown, and the
    /// count starts over once the state is known.
    // spectra-scenario: health-checking / Fast checks stop after rise + fall
    #[test]
    fn fast_waits_are_capped_while_unknown() {
        use HealthState::*;
        let s = Settings::default(); // rise 2, fall 3
        let down = CheckResult::Down("refused".into());
        let mut n = 0;
        let fast: Vec<bool> = (0..7)
            .map(|_| take_fast_wait(Unknown, &down, &s, &mut n))
            .collect();
        assert_eq!(fast, [true, true, true, true, true, false, false]);
        assert!(!take_fast_wait(Healthy, &CheckResult::Up, &s, &mut n));
        assert!(
            take_fast_wait(Unknown, &down, &s, &mut n),
            "count started over"
        );
    }

    /// Spec "Check scheduling with jitter and no overlap", example table.
    // spectra-scenario: health-checking / Spacing between checks
    // spectra-scenario: health-checking / Fast checks until the state is known / wait before the next check
    #[test]
    fn wait_after_a_check() {
        use HealthState::*;
        let mut rng = StdRng::seed_from_u64(7);
        let ms = Duration::from_millis;
        let up = CheckResult::Up;
        let down = CheckResult::Down("refused".into());
        let error = CheckResult::Error("plugin p unavailable".into());
        let wait_after = |state, result, interval, rng: &mut StdRng| {
            let s = Settings {
                interval,
                jitter: 0.1,
                ..Settings::default()
            };
            if take_fast_wait(state, result, &s, &mut 0) {
                fast_interval(interval)
            } else {
                next_wait(interval, s.jitter, rng)
            }
        };
        for (interval, state, result, want) in [
            (ms(2000), Unknown, &up, Some(ms(200))),
            (ms(2000), Unknown, &down, Some(ms(200))),
            (ms(2000), Unknown, &error, None),
            (ms(2000), Healthy, &up, None),
            (ms(2000), Unhealthy, &down, None),
            (ms(100), Unknown, &up, Some(ms(100))),
        ] {
            for _ in 0..100 {
                let w = wait_after(state, result, interval, &mut rng);
                match want {
                    Some(fast) => assert_eq!(w, fast, "{state} {result:?}"),
                    None => assert!(
                        w >= interval.mul_f64(0.9) && w <= interval.mul_f64(1.1),
                        "{state} {result:?}: {w:?}"
                    ),
                }
            }
        }
    }

    // spectra-scenario: health-checking / Spacing between checks
    // spectra-scenario: health-checking / Zero jitter
    #[test]
    fn wait_bounds() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..10_000 {
            let w = next_wait(Duration::from_secs(2), 0.10, &mut rng);
            assert!(
                w >= Duration::from_millis(1800) && w <= Duration::from_millis(2200),
                "{w:?}"
            );
            let f = first_delay(Duration::from_secs(2), &mut rng);
            assert!(f < Duration::from_millis(200), "{f:?}");
            let f = first_delay(Duration::from_millis(50), &mut rng);
            assert!(f < Duration::from_millis(50), "{f:?}");
        }
        assert_eq!(
            next_wait(Duration::from_secs(1), 0.0, &mut rng),
            Duration::from_secs(1)
        );
    }

    /// Checker that takes `took` and records in-flight count and start times.
    #[derive(Debug)]
    struct Recording {
        took: Duration,
        result: CheckResult,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        starts: Mutex<Vec<Instant>>,
    }

    impl Checker for Recording {
        fn check(&self, _: CheckRequest) -> BoxFuture<'_, CheckResult> {
            Box::pin(async move {
                self.starts.lock().unwrap().push(Instant::now());
                let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(n, Ordering::SeqCst);
                tokio::time::sleep(self.took).await;
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                self.result.clone()
            })
        }
    }

    fn recording(took: Duration, result: CheckResult) -> Arc<Recording> {
        Arc::new(Recording {
            took,
            result,
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            starts: Mutex::new(Vec::new()),
        })
    }

    fn update(m: WriterMsg) -> BackendUpdate {
        match m {
            WriterMsg::Update(u) => u,
            other => panic!("unexpected {other:?}"),
        }
    }

    fn backend() -> Backend {
        Backend::new("10.0.0.11:8080".parse().unwrap())
    }

    // spectra-scenario: health-checking / Zero jitter
    #[tokio::test(start_paused = true)]
    async fn checks_never_overlap_and_wait_after_finishing() {
        let chk = recording(Duration::from_millis(900), CheckResult::Up);
        let settings = Settings {
            interval: Duration::from_secs(1),
            jitter: 0.0,
            ..Settings::default()
        };
        let (_stx, srx) = watch::channel(settings);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let h = spawn_backend(
            "api.svc.emfor".into(),
            backend(),
            chk.clone(),
            0,
            srx,
            tx,
            PeerLink::default(),
        );
        tokio::time::sleep(Duration::from_secs(20)).await;
        h.abort();
        assert_eq!(chk.max_in_flight.load(Ordering::SeqCst), 1);
        let starts = chk.starts.lock().unwrap().clone();
        assert!(starts.len() >= 9, "{} checks", starts.len());
        // The first `up` leaves the backend unknown (rise = 2): 900ms check
        // + 200ms fast wait. Healthy after the second: 900ms + 1s, no jitter.
        assert_eq!(starts[1] - starts[0], Duration::from_millis(1100));
        for w in starts[1..].windows(2) {
            assert_eq!(w[1] - w[0], Duration::from_millis(1900));
        }
        let first = update(rx.recv().await.unwrap());
        assert_eq!(first.state, HealthState::Unknown);
        assert_eq!(first.outcome, CheckOutcome::Up);
        let second = update(rx.recv().await.unwrap());
        assert_eq!(
            second.transition,
            Some(Transition {
                from: HealthState::Unknown,
                to: HealthState::Healthy
            })
        );
    }

    #[test]
    fn outcome_of_each_result() {
        assert_eq!(CheckOutcome::of(&CheckResult::Up), CheckOutcome::Up);
        assert_eq!(
            CheckOutcome::of(&CheckResult::Down("refused".into())),
            CheckOutcome::Down
        );
        assert_eq!(
            CheckOutcome::of(&CheckResult::Error("no such file".into())),
            CheckOutcome::Error
        );
    }

    /// Checker returning `up` for the first `ups` checks, then `down("connection refused")`.
    #[derive(Debug)]
    struct UpThenRefused {
        ups: AtomicUsize,
    }

    impl Checker for UpThenRefused {
        fn check(&self, _: CheckRequest) -> BoxFuture<'_, CheckResult> {
            Box::pin(async move {
                let left = self.ups.load(Ordering::SeqCst);
                if left > 0 {
                    self.ups.store(left - 1, Ordering::SeqCst);
                    CheckResult::Up
                } else {
                    CheckResult::Down("connection refused".into())
                }
            })
        }
    }

    // spectra-scenario: health-checking / Transition is logged
    #[tokio::test(start_paused = true)]
    #[tracing_test::traced_test]
    async fn transition_is_logged() {
        // Spec scenario: healthy -> unhealthy after `down` results with reason "connection refused".
        let chk = Arc::new(UpThenRefused {
            ups: AtomicUsize::new(2),
        });
        let (_stx, srx) = watch::channel(Settings::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let h = spawn_backend(
            "api.svc.emfor".into(),
            backend(),
            chk,
            0,
            srx,
            tx,
            PeerLink::default(),
        );
        tokio::time::sleep(Duration::from_secs(20)).await;
        h.abort();
        assert!(logs_contain("INFO"));
        assert!(logs_contain(
            "backend 10.0.0.11:8080 of api.svc.emfor changed from healthy to unhealthy (connection refused)"
        ));
        for field in [
            "event=backend_state_changed",
            "service=api.svc.emfor",
            "backend=10.0.0.11:8080",
            "from=healthy",
            "to=unhealthy",
            "reason=\"connection refused\"",
        ] {
            assert!(logs_contain(field), "{field}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn new_settings_apply_without_reset() {
        let chk = recording(Duration::from_millis(1), CheckResult::Up);
        let s1 = Settings {
            interval: Duration::from_secs(1),
            jitter: 0.0,
            ..Settings::default()
        };
        let (stx, srx) = watch::channel(s1);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let h = spawn_backend(
            "a".into(),
            backend(),
            chk.clone(),
            0,
            srx,
            tx,
            PeerLink::default(),
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        stx.send(Settings {
            interval: Duration::from_secs(3),
            ..s1
        })
        .unwrap();
        tokio::time::sleep(Duration::from_secs(20)).await;
        h.abort();
        let mut last = None;
        while let Ok(u) = rx.try_recv() {
            last = Some(update(u));
        }
        assert_eq!(last.unwrap().state, HealthState::Healthy);
        let starts = chk.starts.lock().unwrap().clone();
        let gap = starts[starts.len() - 1] - starts[starts.len() - 2];
        assert_eq!(gap, Duration::from_millis(3001));
    }

    /// Spec "Check scheduling with jitter and no overlap": a reload that
    /// shortens `interval` applies to the wait already under way.
    // spectra-scenario: health-checking / Reload shortens the wait under way
    #[tokio::test(start_paused = true)]
    async fn new_interval_cuts_the_current_wait_short() {
        let chk = recording(Duration::from_millis(1), CheckResult::Up);
        let s1 = Settings {
            interval: Duration::from_secs(600),
            jitter: 0.0,
            ..Settings::default()
        };
        let (stx, srx) = watch::channel(s1);
        let (tx, _rx) = mpsc::unbounded_channel();
        let h = spawn_backend(
            "a".into(),
            backend(),
            chk.clone(),
            0,
            srx,
            tx,
            PeerLink::default(),
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(chk.starts.lock().unwrap().len(), 2, "healthy, waiting 600s");
        let reloaded = Instant::now();
        stx.send(Settings {
            interval: Duration::from_secs(2),
            ..s1
        })
        .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        h.abort();
        let starts = chk.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 4, "{starts:?}");
        // The last check ended more than 2s before the reload: at once.
        assert_eq!(starts[2], reloaded);
        assert_eq!(starts[3] - starts[2], Duration::from_millis(2001));
    }

    /// Checker giving up, down, down, up, down, down and so on: with rise 2
    /// and fall 3 neither count is ever reached.
    #[derive(Debug, Default)]
    struct Alternating {
        n: AtomicUsize,
    }

    impl Checker for Alternating {
        fn check(&self, _: CheckRequest) -> BoxFuture<'_, CheckResult> {
            Box::pin(async move {
                if self.n.fetch_add(1, Ordering::SeqCst).is_multiple_of(3) {
                    CheckResult::Up
                } else {
                    CheckResult::Down("refused".into())
                }
            })
        }
    }

    /// Spec "Check scheduling with jitter and no overlap": the fast pace
    /// while unknown lasts `rise + fall` waits at most.
    // spectra-scenario: health-checking / Fast checks stop after rise + fall
    #[tokio::test(start_paused = true)]
    async fn fast_checks_while_unknown_are_capped() {
        let chk = Arc::new(Alternating::default());
        let settings = Settings {
            interval: Duration::from_secs(2),
            jitter: 0.0,
            ..Settings::default()
        };
        let (_stx, srx) = watch::channel(settings);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let h = spawn_backend(
            "a".into(),
            backend(),
            chk.clone(),
            0,
            srx,
            tx,
            PeerLink::default(),
        );
        // First check at d < 200ms, five checks 200ms apart (rise + fall =
        // 5 fast waits), the sixth at d + 1s, then one every 2s: the 13th
        // at d + 15s.
        tokio::time::sleep(Duration::from_millis(15_500)).await;
        h.abort();
        let mut states = Vec::new();
        while let Ok(u) = rx.try_recv() {
            states.push(update(u).state);
        }
        assert!(states.iter().all(|s| *s == HealthState::Unknown));
        assert_eq!(chk.n.load(Ordering::SeqCst), 13);
    }

    /// Spec peer-group "whether a received down message starts a fast
    /// recheck run" (interval 2s, fall 3: cooldown 6s).
    // spectra-scenario: peer-group / Startup failures are not announced / whether a received down message starts a fast recheck run
    // spectra-scenario: peer-group / Assigned checkers stop being live / whether a failed own check starts a fast recheck run
    #[test]
    fn whether_a_report_starts_a_fast_run() {
        use HealthState::*;
        let s = Settings::default();
        let now = Instant::now() + Duration::from_secs(100);
        let ago = |secs: u64| Some(now - Duration::from_secs(secs));
        for (state, in_run, last_end, want) in [
            (Healthy, false, None, true),
            (Healthy, false, ago(7), true),
            (Healthy, false, ago(1), false),
            (Healthy, true, None, false),
            (Unhealthy, false, None, false),
            (Unknown, false, None, false),
        ] {
            assert_eq!(
                starts_fast_run(state, in_run, last_end, now, &s),
                want,
                "{state} in_run={in_run} {last_end:?}"
            );
        }
    }

    /// Checker that is `up` until `down` is set; each check takes 10ms.
    #[derive(Debug, Default)]
    struct Switch {
        down: std::sync::atomic::AtomicBool,
        /// Answer `error` (checked before `down`).
        error: std::sync::atomic::AtomicBool,
        starts: Mutex<Vec<Instant>>,
    }

    impl Checker for Switch {
        fn check(&self, _: CheckRequest) -> BoxFuture<'_, CheckResult> {
            Box::pin(async move {
                self.starts.lock().unwrap().push(Instant::now());
                tokio::time::sleep(Duration::from_millis(10)).await;
                if self.error.load(Ordering::SeqCst) {
                    CheckResult::Error("plugin p unavailable".into())
                } else if self.down.load(Ordering::SeqCst) {
                    CheckResult::Down("connection refused".into())
                } else {
                    CheckResult::Up
                }
            })
        }
    }

    const DIGEST: &str = "0123456789abcdef0123456789abcdef";

    fn member(i: u8) -> std::net::SocketAddr {
        format!("10.0.0.{i}:5302").parse().unwrap()
    }

    fn peer_channel() -> (crate::peers::PeerSender, mpsc::Receiver<PeerOut>) {
        crate::peers::PeerSender::channel(Arc::default())
    }

    /// Peer hooks of a daemon at `me` whose service `a` has [`DIGEST`]; no
    /// member is live yet.
    fn hooks(out: crate::peers::PeerSender, me: &str) -> PeerHooks {
        let targets = crate::peers::Targets::default();
        targets.replace(std::collections::HashMap::from([(
            "a".to_string(),
            crate::peers::ServiceTargets {
                digest: DIGEST.into(),
                timeout: Settings::default().timeout,
                backends: std::collections::HashMap::new(),
            },
        )]));
        PeerHooks {
            out,
            quorum: Arc::new(crate::quorum::Quorum::new(me.parse().unwrap())),
            targets,
        }
    }

    /// A backend of service `a` checked by `chk` (interval 1s, fall 3, no
    /// jitter) at daemon 10.0.0.`me` with members .5 to .9 live, which
    /// already holds the results `kept` (by member) for it. For backend
    /// 10.0.0.11:8080 of `a` the assigned checkers are .7, .6 and .9 in
    /// that order. Runs for 5 seconds.
    async fn with_votes(
        me: u8,
        kept: &[(u8, Outcome)],
        chk: Arc<Switch>,
    ) -> (Vec<BackendUpdate>, Vec<PeerOut>) {
        let (otx, mut orx) = peer_channel();
        let h = hooks(otx, &member(me).to_string());
        h.quorum.set_live((5..=9).map(member));
        let send = |h: &PeerHooks, kept: &[(u8, Outcome)]| {
            for (from, outcome) in kept {
                let r = crate::peers::ResultMsg {
                    service: "a".into(),
                    digest: DIGEST.into(),
                    backend: "10.0.0.11:8080".into(),
                    outcome: outcome.clone(),
                    interval_ms: 3_600_000,
                };
                h.quorum.record(member(*from), &r, Instant::now());
            }
        };
        send(&h, kept);
        // The other checkers keep sending, so each check time has new votes.
        let (sender, resend) = (h.clone(), kept.to_vec());
        let repeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                send(&sender, &resend);
            }
        });
        let settings = Settings {
            interval: Duration::from_secs(1),
            jitter: 0.0,
            ..Settings::default()
        };
        let (_stx, srx) = watch::channel(settings);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(h),
        };
        let task = spawn_backend("a".into(), backend(), chk, 0, srx, tx, link);
        tokio::time::sleep(Duration::from_secs(5)).await;
        task.abort();
        repeat.abort();
        let mut updates = Vec::new();
        while let Ok(u) = rx.try_recv() {
            updates.push(update(u));
        }
        let mut out = Vec::new();
        while let Ok(o) = orx.try_recv() {
            out.push(o);
        }
        (updates, out)
    }

    /// Spec health-checking "Combined result feeds the state machine": two
    /// other assigned checkers report down, this daemon's own checks pass.
    // spectra-scenario: peer-group / Assigned checkers among five live members
    // spectra-scenario: peer-group / Two of three assigned checkers see the backend down
    // spectra-scenario: health-checking / Combined result feeds the state machine
    // spectra-scenario: health-checking / Transition caused by peers
    #[tokio::test(start_paused = true)]
    #[tracing_test::traced_test]
    async fn two_down_votes_make_an_up_backend_unhealthy() {
        let refused = || Outcome::Down("refused".into());
        let (updates, out) = with_votes(
            7,
            &[(6, refused()), (9, refused())],
            Arc::new(Switch::default()),
        )
        .await;
        let states: Vec<_> = updates.iter().map(|u| u.state).collect();
        assert_eq!(
            &states[..3],
            &[
                HealthState::Unknown,
                HealthState::Unknown,
                HealthState::Unhealthy
            ]
        );
        assert_eq!(updates[2].reason.as_deref(), Some("peers 2/3: refused"));
        assert_eq!(
            updates[2].latency_us, None,
            "a combined down is no latency sample"
        );
        // The state change line is the same one as for an own check.
        for field in [
            "event=backend_state_changed",
            "to=unhealthy",
            "reason=\"peers 2/3: refused\"",
        ] {
            assert!(logs_contain(field), "{field}");
        }
        // Assigned: every own result (up) goes out, nothing else.
        assert_eq!(out.len(), updates.len());
        for o in &out {
            let PeerOut::Result(r) = o else {
                panic!("only results are sent: {o:?}");
            };
            assert_eq!(
                (&*r.service, r.backend.as_str(), &r.outcome, r.interval),
                ("a", "10.0.0.11:8080", &Outcome::Up, Duration::from_secs(1))
            );
        }
    }

    /// Spec peer-group "Only one daemon sees the backend down".
    // spectra-scenario: peer-group / Only one daemon sees the backend down
    #[tokio::test(start_paused = true)]
    async fn own_down_against_up_votes_is_local() {
        let chk = Arc::new(Switch::default());
        chk.down.store(true, Ordering::SeqCst);
        let (updates, out) = with_votes(7, &[(6, Outcome::Up), (9, Outcome::Up)], chk).await;
        assert_eq!(updates[2].state, HealthState::Unhealthy);
        assert_eq!(
            updates[2].reason.as_deref(),
            Some("local: connection refused")
        );
        assert!(
            matches!(&out[0], PeerOut::Result(r) if r.outcome == Outcome::Down("connection refused".into()))
        );
    }

    /// Spec peer-group "Not an assigned checker" and "Error results are not
    /// sent".
    // spectra-scenario: peer-group / Not an assigned checker
    // spectra-scenario: peer-group / Error results are not sent
    #[tokio::test(start_paused = true)]
    async fn results_only_from_assigned_checkers_and_not_for_errors() {
        let (updates, out) = with_votes(5, &[], Arc::new(Switch::default())).await;
        assert_eq!(updates.last().unwrap().state, HealthState::Healthy);
        assert!(out.is_empty(), "{out:?}");
        let chk = Arc::new(Switch::default());
        chk.error.store(true, Ordering::SeqCst);
        let (_updates, out) = with_votes(7, &[], chk).await;
        assert!(out.is_empty(), "{out:?}");
    }

    /// Checker whose check is interrupted by a reload that gives service
    /// `a` another digest (as a changed `timeout` does).
    #[derive(Debug)]
    struct ReloadDuringCheck(crate::peers::Targets);

    impl Checker for ReloadDuringCheck {
        fn check(&self, _: CheckRequest) -> BoxFuture<'_, CheckResult> {
            Box::pin(async move {
                self.0.replace(std::collections::HashMap::from([(
                    "a".to_string(),
                    crate::peers::ServiceTargets {
                        digest: "e".repeat(32),
                        timeout: Duration::from_millis(100),
                        backends: std::collections::HashMap::new(),
                    },
                )]));
                CheckResult::Up
            })
        }
    }

    /// A result carries the digest of the definition its check ran with,
    /// not the one a reload during the check brought.
    #[tokio::test(start_paused = true)]
    async fn result_carries_the_digest_its_check_ran_with() {
        let (otx, mut orx) = peer_channel();
        let h = hooks(otx, &member(7).to_string());
        h.quorum.set_live((5..=9).map(member));
        let chk = Arc::new(ReloadDuringCheck(h.targets.clone()));
        let (_stx, srx) = watch::channel(Settings::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(h),
        };
        let task = spawn_backend("a".into(), backend(), chk, 0, srx, tx, link);
        tokio::time::sleep(Duration::from_secs(1)).await;
        task.abort();
        let Ok(PeerOut::Result(r)) = orx.try_recv() else {
            panic!("an assigned checker sends its result");
        };
        assert_eq!(r.digest, DIGEST);
    }

    /// A reload that changes only `timeout` keeps the task and reaches the
    /// peer targets before the task's settings. A check in between runs with
    /// the old timeout, so its result carries the old digest.
    #[tokio::test(start_paused = true)]
    async fn check_between_the_steps_of_a_reload_carries_the_old_digest() {
        let (otx, mut orx) = peer_channel();
        let h = hooks(otx, &member(7).to_string());
        h.quorum.set_live((5..=9).map(member));
        let targets = h.targets.clone();
        let old = Settings {
            jitter: 0.0,
            ..Settings::default()
        };
        let (stx, srx) = watch::channel(old);
        let (tx, _rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(h),
        };
        let mut digests = || {
            let mut sent = Vec::new();
            while let Ok(o) = orx.try_recv() {
                if let PeerOut::Result(r) = o {
                    sent.push(r.digest);
                }
            }
            sent.dedup();
            sent
        };
        let chk = Arc::new(Switch::default());
        let task = spawn_backend("a".into(), backend(), chk, 0, srx, tx, link);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(digests(), [DIGEST]);

        let changed = Settings {
            timeout: Duration::from_millis(100),
            ..old
        };
        let new_digest = "e".repeat(32);
        targets.replace(std::collections::HashMap::from([(
            "a".to_string(),
            crate::peers::ServiceTargets {
                digest: new_digest.clone(),
                timeout: changed.timeout,
                backends: std::collections::HashMap::new(),
            },
        )]));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(digests(), [DIGEST], "the settings are still the old ones");
        stx.send_replace(changed);
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(digests(), [new_digest]);
        task.abort();
    }

    fn votes(has_checkers: bool, assigned: bool, kept: &[Outcome]) -> Votes {
        let down = kept
            .iter()
            .filter(|o| matches!(o, Outcome::Down(_)))
            .count() as u32;
        Votes {
            has_checkers,
            assigned,
            fresh: kept.len() as u32,
            down,
            up: kept.len() as u32 - down,
            // All new; `split_check_time_table` adds the counted case.
            new_down: down,
            new_up: kept.len() as u32 - down,
            down_reason: kept.iter().find_map(|o| match o {
                Outcome::Down(r) => Some(r.clone()),
                Outcome::Up => None,
            }),
        }
    }

    /// Spec peer-group "what this daemon does at one check time", row by
    /// row, then the cases that always check. Where the table's action is
    /// an own check, its applied result is the combined result, covered by
    /// quorum.rs `combined_result_table`.
    // spectra-scenario: peer-group / Assigned checkers stop being live / what this daemon does at one check time
    #[test]
    fn split_check_time_table() {
        let up = || Outcome::Up;
        let refused = || Outcome::Down("refused".into());
        let region_down = || Step::Decided(CheckResult::Down("peers 2/3: refused".into()));
        /// (last own up, has latency, decided in a row, votes, step)
        type Row = (Option<bool>, bool, u32, Vec<Outcome>, Step);
        let rows: [Row; 11] = [
            (None, false, 0, vec![up(), up(), up()], Step::Check),
            (
                Some(true),
                true,
                0,
                vec![up(), up(), up()],
                Step::Decided(CheckResult::Up),
            ),
            (
                Some(true),
                true,
                1,
                vec![up(), up(), up()],
                Step::Decided(CheckResult::Up),
            ),
            (
                Some(true),
                true,
                1,
                vec![refused(), refused(), up()],
                region_down(),
            ),
            (
                Some(true),
                false,
                1,
                vec![refused(), refused(), up()],
                region_down(),
            ),
            (Some(true), false, 0, vec![up(), up(), up()], Step::Check),
            (Some(true), true, 2, vec![up(), up(), up()], Step::Check),
            (Some(true), true, 1, vec![up(), refused()], Step::Check),
            (Some(true), true, 1, vec![], Step::Check),
            (Some(false), true, 0, vec![up(), up(), up()], Step::Check),
            (Some(false), true, 0, vec![up(), up()], Step::Check),
        ];
        for (i, (last_own_up, latency, in_row, kept, want)) in rows.into_iter().enumerate() {
            let v = votes(true, false, &kept);
            assert_eq!(
                split(&v, last_own_up, latency, in_row, false),
                want,
                "row {i}"
            );
        }
        let all_up = [up(), up(), up()];
        let check = |v: Votes, fast| split(&v, Some(true), true, 0, fast);
        assert_eq!(
            check(votes(true, false, &all_up), true),
            Step::Check,
            "fast run"
        );
        assert_eq!(
            check(votes(true, true, &all_up), false),
            Step::Check,
            "assigned"
        );
        assert_eq!(
            check(votes(false, false, &[]), false),
            Step::Check,
            "no checkers"
        );
        // Votes an earlier check time counted decide nothing.
        let counted = |kept: &[Outcome]| Votes {
            new_down: 0,
            new_up: 0,
            ..votes(true, false, kept)
        };
        assert_eq!(check(counted(&all_up), false), Step::Check, "counted up");
        assert_eq!(
            check(counted(&[refused(), refused(), up()]), false),
            Step::Check,
            "counted down"
        );
    }

    /// Daemon .5, not an assigned checker of 10.0.0.11:8080 (assigned .7,
    /// .6, .9), with up results kept from all three (fresh for an hour);
    /// interval 1s, no jitter, fall 3.
    async fn not_assigned() -> (
        Arc<Switch>,
        PeerHooks,
        mpsc::UnboundedReceiver<WriterMsg>,
        mpsc::Receiver<PeerOut>,
        JoinHandle<()>,
    ) {
        not_assigned_with_fall(3).await
    }

    /// [`not_assigned`] with another `fall`.
    async fn not_assigned_with_fall(
        fall: u32,
    ) -> (
        Arc<Switch>,
        PeerHooks,
        mpsc::UnboundedReceiver<WriterMsg>,
        mpsc::Receiver<PeerOut>,
        JoinHandle<()>,
    ) {
        with_live(5..=9, fall).await
    }

    /// Daemon .5 with members `live` live and up results kept from .7, .6
    /// and .9 (fresh for an hour); interval 1s, no jitter.
    async fn with_live(
        live: impl IntoIterator<Item = u8>,
        fall: u32,
    ) -> (
        Arc<Switch>,
        PeerHooks,
        mpsc::UnboundedReceiver<WriterMsg>,
        mpsc::Receiver<PeerOut>,
        JoinHandle<()>,
    ) {
        let (chk, h, rx, orx, task, _link) = with_live_link(live, fall).await;
        (chk, h, rx, orx, task)
    }

    /// [`with_live`], also returning the peer link for sending reports.
    async fn with_live_link(
        live: impl IntoIterator<Item = u8>,
        fall: u32,
    ) -> (
        Arc<Switch>,
        PeerHooks,
        mpsc::UnboundedReceiver<WriterMsg>,
        mpsc::Receiver<PeerOut>,
        JoinHandle<()>,
        PeerLink,
    ) {
        let (otx, orx) = peer_channel();
        let h = hooks(otx, "10.0.0.5:5302");
        h.quorum.set_live(live.into_iter().map(member));
        record_all(&h, [Outcome::Up, Outcome::Up, Outcome::Up]);
        // The assigned checkers keep sending, as they do after each own
        // check; a vote counts at one check time only.
        let sender = h.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Some(o) = SENDING.with(|s| s.borrow().clone()) {
                    record_once(&sender, o);
                }
            }
        });
        let settings = Settings {
            interval: Duration::from_secs(1),
            jitter: 0.0,
            fall,
            ..Settings::default()
        };
        let (_stx, srx) = watch::channel(settings);
        let (tx, rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(h.clone()),
        };
        let chk = Arc::new(Switch::default());
        let task = spawn_backend("a".into(), backend(), chk.clone(), 0, srx, tx, link.clone());
        (chk, h, rx, orx, task, link)
    }

    /// Spec peer-group "Services left out of the peer group": with
    /// `peers = false` the votes are not counted, every check time is an
    /// own check, and nothing is sent to the peer task.
    // spectra-scenario: peer-group / Leaving the group on reload drops kept state
    // spectra-scenario: peer-group / Leaving the group on reload drops kept state / what this daemon does for one backend
    #[tokio::test(start_paused = true)]
    async fn service_left_out_ignores_votes() {
        let (otx, mut orx) = peer_channel();
        let h = hooks(otx, "10.0.0.5:5302");
        h.quorum.set_live((5..=9).map(member));
        record_all(
            &h,
            [
                Outcome::Down("refused".into()),
                Outcome::Down("refused".into()),
                Outcome::Up,
            ],
        );
        let settings = Settings {
            interval: Duration::from_secs(1),
            jitter: 0.0,
            peers: false,
            ..Settings::default()
        };
        let (_stx, srx) = watch::channel(settings);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(h.clone()),
        };
        let chk = Arc::new(Switch::default());
        let task = spawn_backend("a".into(), backend(), chk.clone(), 0, srx, tx, link);
        let mut own = Vec::new();
        let mut last = None;
        for _ in 0..6 {
            let (u, n, _) = next(&mut rx, &chk).await;
            own.push(n);
            last = Some(u);
        }
        task.abort();
        assert_eq!(own, [1, 2, 3, 4, 5, 6], "an own check at every check time");
        let last = last.expect("six updates were received");
        assert_eq!(last.state, HealthState::Healthy);
        assert_eq!(last.reason, None, "own up result, votes not counted");
        assert_eq!(h.quorum.skipped(), 0);
        assert!(orx.try_recv().is_err(), "nothing sent to the peer task");
    }

    thread_local! {
        /// The results the assigned checkers of [`with_live_link`] keep
        /// sending, `None` once they stop.
        static SENDING: std::cell::RefCell<Option<[Outcome; 3]>> =
            const { std::cell::RefCell::new(None) };
    }

    /// From now on the assigned checkers .7, .6 and .9 send these results,
    /// in that (rank) order, every 100 ms: each check time has new votes.
    fn record_all(h: &PeerHooks, outcomes: [Outcome; 3]) {
        SENDING.with(|s| *s.borrow_mut() = Some(outcomes.clone()));
        record_once(h, outcomes);
    }

    /// The assigned checkers send these results once and then nothing.
    fn record_only_once(h: &PeerHooks, outcomes: [Outcome; 3]) {
        SENDING.with(|s| *s.borrow_mut() = None);
        record_once(h, outcomes);
    }

    /// Keep results from .7, .6 and .9, in that (rank) order.
    fn record_once(h: &PeerHooks, outcomes: [Outcome; 3]) {
        for (from, outcome) in [7, 6, 9].into_iter().zip(outcomes) {
            let r = crate::peers::ResultMsg {
                service: "a".into(),
                digest: DIGEST.into(),
                backend: "10.0.0.11:8080".into(),
                outcome,
                interval_ms: 3_600_000,
            };
            h.quorum.record(member(from), &r, Instant::now());
        }
    }

    /// The next update, with the number of own checks made so far and the
    /// time it arrived.
    async fn next(
        rx: &mut mpsc::UnboundedReceiver<WriterMsg>,
        chk: &Switch,
    ) -> (BackendUpdate, usize, Instant) {
        let u = update(rx.recv().await.unwrap());
        (u, chk.starts.lock().unwrap().len(), Instant::now())
    }

    /// Spec peer-group "Sparse own checks while the assigned checkers see
    /// the backend up" and health-checking "Check times decided by votes
    /// keep the schedule".
    // spectra-scenario: peer-group / Sparse own checks while the assigned checkers see the backend up
    // spectra-scenario: health-checking / Check times decided by votes keep the schedule
    #[tokio::test(start_paused = true)]
    async fn sparse_own_checks_while_the_region_is_up() {
        let (chk, h, mut rx, _orx, task) = not_assigned().await;
        let mut own = Vec::new();
        let mut at = Vec::new();
        let mut last = None;
        for _ in 0..10 {
            let (u, n, t) = next(&mut rx, &chk).await;
            own.push(n);
            at.push(t);
            last = Some(u);
        }
        task.abort();
        assert_eq!(own, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4]);
        assert_eq!(h.quorum.skipped(), 6);
        let last = last.unwrap();
        assert_eq!(last.state, HealthState::Healthy);
        assert!(last.latency_us.is_some(), "kept from the own checks");
        assert_eq!(
            at[8] - at[7],
            Duration::from_secs(1),
            "decided by votes, healthy"
        );
    }

    /// Spec peer-group "Local failure while the region is up": the failed
    /// own check at the 4th check time starts a fast recheck run, so the
    /// next two own checks follow 200 ms apart (plus the 10 ms check).
    // spectra-scenario: peer-group / Local failure while the region is up
    // spectra-scenario: peer-group / Assigned checkers stop being live / whether a failed own check starts a fast recheck run
    #[tokio::test(start_paused = true)]
    async fn local_failure_while_the_region_is_up() {
        let (chk, _h, mut rx, mut orx, task) = not_assigned().await;
        for _ in 0..3 {
            next(&mut rx, &chk).await;
        }
        chk.down.store(true, Ordering::SeqCst);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (u, n, _) = next(&mut rx, &chk).await;
            seen.push((u.state, n));
            if u.state == HealthState::Unhealthy {
                assert_eq!(u.reason.as_deref(), Some("local: connection refused"));
            }
        }
        task.abort();
        assert_eq!(
            seen,
            [
                (HealthState::Healthy, 2),
                (HealthState::Healthy, 3),
                (HealthState::Unhealthy, 4),
            ],
            "own checks at the 4th check time and twice right after"
        );
        let starts = chk.starts.lock().unwrap().clone();
        let fast = FAST_INTERVAL + Duration::from_millis(10);
        assert_eq!(starts[2] - starts[1], fast);
        assert_eq!(starts[3] - starts[2], fast);
        let mut downs = 0;
        while let Ok(o) = orx.try_recv() {
            assert!(
                matches!(o, PeerOut::Down(_)),
                "not assigned: no result sent"
            );
            downs += 1;
        }
        assert_eq!(downs, 1, "an own check's move is announced");
    }

    /// Spec peer-group "Assigned checker does not start a run on its own
    /// failure": with three live candidates (.5, .6, .7) every one is an
    /// assigned checker, and a failed own check against two `up` votes is
    /// followed by the next check one `interval` later.
    // spectra-scenario: peer-group / Assigned checker does not start a run on its own failure
    // spectra-scenario: peer-group / Assigned checkers stop being live / whether a failed own check starts a fast recheck run
    #[tokio::test(start_paused = true)]
    async fn assigned_checker_does_not_start_a_run_on_its_own_failure() {
        let (chk, _h, mut rx, _orx, task) = with_live([6, 7], 3).await;
        // `rise = 2`: healthy after two own checks.
        for _ in 0..2 {
            next(&mut rx, &chk).await;
        }
        chk.down.store(true, Ordering::SeqCst);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (u, n, _) = next(&mut rx, &chk).await;
            seen.push((u.state, n));
        }
        task.abort();
        assert_eq!(
            seen,
            [
                (HealthState::Healthy, 3),
                (HealthState::Healthy, 4),
                (HealthState::Unhealthy, 5),
            ]
        );
        let starts = chk.starts.lock().unwrap().clone();
        let interval = Duration::from_secs(1) + Duration::from_millis(10);
        assert_eq!(starts[3] - starts[2], interval);
        assert_eq!(starts[4] - starts[3], interval);
    }

    /// Spec peer-group "whether a failed own check starts a fast recheck
    /// run", the row with a run in progress: a local failure at the first
    /// check of a run started by a peer's report does not start another,
    /// so the run, whose later checks give `error`, ends after `fall` = 3
    /// checks.
    // spectra-scenario: peer-group / Assigned checkers stop being live / whether a failed own check starts a fast recheck run
    #[tokio::test(start_paused = true)]
    async fn local_failure_during_a_run_keeps_the_run() {
        let (chk, _h, mut rx, _orx, task, link) = with_live_link(5..=9, 3).await;
        for _ in 0..3 {
            next(&mut rx, &chk).await;
        }
        let before = chk.starts.lock().unwrap().len();
        chk.down.store(true, Ordering::SeqCst);
        link.recheck.send(report());
        let (u, _, _) = next(&mut rx, &chk).await;
        assert_eq!(u.reason.as_deref(), Some("local: connection refused"));
        assert_eq!(u.state, HealthState::Healthy);
        chk.error.store(true, Ordering::SeqCst);
        for _ in 0..3 {
            next(&mut rx, &chk).await;
        }
        task.abort();
        let starts = chk.starts.lock().unwrap()[before..].to_vec();
        let fast = FAST_INTERVAL + Duration::from_millis(10);
        assert_eq!(starts[1] - starts[0], fast);
        assert_eq!(starts[2] - starts[1], fast);
        assert!(
            starts[3] - starts[2] >= Duration::from_secs(1),
            "the run ended after 3 checks: {:?}",
            starts[3] - starts[2]
        );
    }

    /// Spec peer-group "whether a failed own check starts a fast recheck
    /// run", the row whose last run ended too recently: with `fall = 4` a
    /// run ends at an `up` check, and the failure at the next own check,
    /// about 3 s later (less than `fall × interval` = 4 s), starts none.
    // spectra-scenario: peer-group / Assigned checkers stop being live / whether a failed own check starts a fast recheck run
    #[tokio::test(start_paused = true)]
    async fn no_new_run_soon_after_one_ended() {
        let (chk, _h, mut rx, _orx, task) = not_assigned_with_fall(4).await;
        for _ in 0..3 {
            next(&mut rx, &chk).await;
        }
        chk.down.store(true, Ordering::SeqCst);
        let (_, n, _) = next(&mut rx, &chk).await;
        assert_eq!(n, 2, "the failed own check starts a run");
        chk.down.store(false, Ordering::SeqCst);
        let (u, n, _) = next(&mut rx, &chk).await;
        assert_eq!((u.state, n), (HealthState::Healthy, 3), "the run ends up");
        let first = chk.starts.lock().unwrap().clone();
        assert_eq!(
            first[2] - first[1],
            FAST_INTERVAL + Duration::from_millis(10),
            "the first failure started a fast run"
        );
        for _ in 0..2 {
            let (_, n, _) = next(&mut rx, &chk).await;
            assert_eq!(n, 3, "decided by votes");
        }
        chk.down.store(true, Ordering::SeqCst);
        let (_, n, _) = next(&mut rx, &chk).await;
        assert_eq!(n, 4);
        let (_, n, _) = next(&mut rx, &chk).await;
        assert_eq!(n, 5);
        task.abort();
        let starts = chk.starts.lock().unwrap().clone();
        assert_eq!(
            starts[4] - starts[3],
            Duration::from_secs(1) + Duration::from_millis(10),
            "no fast run: the next own check one interval later"
        );
    }

    /// Spec peer-group "Region down without an own check": the move is made
    /// by the own check at the third check time, so it is announced.
    // spectra-scenario: peer-group / Region down without an own check
    // spectra-scenario: peer-group / Leaving the group on reload drops kept state / what this daemon does for one backend
    #[tokio::test(start_paused = true)]
    async fn region_down_without_an_own_check() {
        let (chk, h, mut rx, mut orx, task) = not_assigned().await;
        // Own checks at the 1st and 4th check times.
        for _ in 0..4 {
            next(&mut rx, &chk).await;
        }
        let refused = || Outcome::Down("refused".into());
        record_all(&h, [refused(), refused(), Outcome::Up]);
        let mut seen = Vec::new();
        for _ in 0..3 {
            let (u, n, _) = next(&mut rx, &chk).await;
            seen.push((u.state, u.reason, n));
        }
        task.abort();
        let reason = Some("peers 2/3: refused".to_string());
        assert_eq!(
            seen,
            [
                (HealthState::Healthy, reason.clone(), 2),
                (HealthState::Healthy, reason.clone(), 2),
                (HealthState::Unhealthy, reason, 3),
            ],
            "two check times decided by votes, then an own check"
        );
        assert!(
            matches!(orx.try_recv(), Ok(PeerOut::Down(_))),
            "the own check's move is announced"
        );
        assert!(orx.try_recv().is_err());
        assert_eq!(
            h.quorum.disagreements(),
            1,
            "the own check passed against the region verdict"
        );
    }

    /// Spec peer-group "Region verdict and combined result", a vote counts
    /// once: two `down` results sent once move `fall` at one check time
    /// only; the own checks after it (`up`) add nothing, so the backend
    /// stays healthy and nothing more is stored.
    // spectra-scenario: peer-group / Votes from members with a longer interval count once
    #[tokio::test(start_paused = true)]
    async fn votes_sent_once_count_once() {
        let (chk, h, mut rx, _orx, task) = not_assigned().await;
        for _ in 0..4 {
            next(&mut rx, &chk).await;
        }
        let refused = || Outcome::Down("refused".into());
        record_only_once(&h, [refused(), refused(), Outcome::Up]);
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut seen = Vec::new();
        let mut not_applied = Vec::new();
        while let Ok(Some(m)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            match m {
                WriterMsg::Checked { outcome, .. } => not_applied.push(outcome),
                m => seen.push(update(m)),
            }
        }
        let own_checks = chk.starts.lock().unwrap().len();
        task.abort();
        // The own checks that only repeated counted votes changed nothing,
        // but they ran: each is still counted.
        assert!(!not_applied.is_empty(), "{seen:?}");
        assert!(
            not_applied.iter().all(|o| *o == CheckOutcome::Up),
            "{not_applied:?}"
        );
        assert!(
            seen.iter().all(|u| u.state == HealthState::Healthy),
            "{seen:?}"
        );
        let by_votes = seen
            .iter()
            .filter(|u| u.reason.as_deref() == Some("peers 2/3: refused"))
            .count();
        assert_eq!(by_votes, 1, "{seen:?}");
        assert!(own_checks >= 6, "own checks once the votes were counted");
    }

    /// Spec peer-group "Moves decided by votes are not announced": with
    /// `fall = 2` the backend turns unhealthy at a check time decided by
    /// votes alone, and nothing is sent.
    // spectra-scenario: peer-group / Moves decided by votes are not announced
    #[tokio::test(start_paused = true)]
    async fn moves_decided_by_votes_are_not_announced() {
        let (chk, h, mut rx, mut orx, task) = not_assigned_with_fall(2).await;
        for _ in 0..4 {
            next(&mut rx, &chk).await;
        }
        let refused = || Outcome::Down("refused".into());
        record_all(&h, [refused(), refused(), Outcome::Up]);
        let mut seen = Vec::new();
        for _ in 0..2 {
            let (u, n, _) = next(&mut rx, &chk).await;
            seen.push((u.state, n));
        }
        task.abort();
        assert_eq!(
            seen,
            [(HealthState::Healthy, 2), (HealthState::Unhealthy, 2)]
        );
        assert!(orx.try_recv().is_err(), "nothing sent");
    }

    /// Spec peer-group "Recovery decided by votes waits for a latency".
    // spectra-scenario: peer-group / Recovery decided by votes waits for a latency
    #[tokio::test(start_paused = true)]
    async fn recovery_by_votes_waits_for_a_latency() {
        // `fall = 2`: unhealthy after two check times decided by votes,
        // before the next own check.
        let (chk, h, mut rx, _orx, task) = not_assigned_with_fall(2).await;
        for _ in 0..4 {
            next(&mut rx, &chk).await;
        }
        let refused = || Outcome::Down("refused".into());
        record_all(&h, [refused(), refused(), Outcome::Up]);
        loop {
            let (u, n, _) = next(&mut rx, &chk).await;
            assert_eq!(n, 2, "turned unhealthy by votes alone");
            if u.state == HealthState::Unhealthy {
                assert_eq!(u.latency_us, None);
                break;
            }
        }
        record_all(&h, [Outcome::Up, Outcome::Up, Outcome::Up]);
        let (u, n, _) = next(&mut rx, &chk).await;
        assert_eq!(n, 3, "an own check, not the votes");
        assert!(u.latency_us.is_some());
        loop {
            let (u, _, _) = next(&mut rx, &chk).await;
            assert!(u.latency_us.is_some(), "{u:?}");
            if u.state == HealthState::Healthy {
                break;
            }
        }
        task.abort();
    }

    /// Spec peer-group "Assigned checkers stop being live": with only one
    /// other member live there are no assigned checkers.
    // spectra-scenario: peer-group / Too few live members
    // spectra-scenario: peer-group / Assigned checkers stop being live
    #[tokio::test(start_paused = true)]
    async fn no_assigned_checkers_check_every_time() {
        let (chk, h, mut rx, _orx, task) = not_assigned().await;
        h.quorum.set_live([member(6)]);
        let mut own = Vec::new();
        for _ in 0..7 {
            own.push(next(&mut rx, &chk).await.1);
        }
        task.abort();
        assert_eq!(own, [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(h.quorum.skipped(), 0);
    }

    fn report() -> crate::peers::PeerReport {
        crate::peers::PeerReport {
            from: "10.0.0.6:5302".parse().unwrap(),
            reason: "connection refused".into(),
        }
    }

    /// Spawn a `Switch` backend with interval 5s, fall 3, jitter 10% and a
    /// peer link; returns once it is healthy and waiting.
    async fn healthy_switch() -> (
        Arc<Switch>,
        PeerLink,
        mpsc::Receiver<PeerOut>,
        mpsc::UnboundedReceiver<WriterMsg>,
        JoinHandle<()>,
        watch::Sender<Settings>,
    ) {
        let chk = Arc::new(Switch::default());
        let settings = Settings {
            interval: Duration::from_secs(5),
            jitter: 0.10,
            ..Settings::default()
        };
        let (stx, srx) = watch::channel(settings);
        let (tx, rx) = mpsc::unbounded_channel();
        let (dtx, drx) = peer_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(hooks(dtx, "10.0.0.5:5302")),
        };
        let h = spawn_backend("a".into(), backend(), chk.clone(), 0, srx, tx, link.clone());
        tokio::time::sleep(Duration::from_secs(8)).await;
        (chk, link, drx, rx, h, stx)
    }

    /// Spec health-checking "Fast recheck run after a peer report".
    // spectra-scenario: peer-group / Peer sees the failure first
    // spectra-scenario: health-checking / Fast recheck run after a peer report
    #[tokio::test(start_paused = true)]
    async fn fast_recheck_run_after_a_peer_report() {
        let (chk, link, mut drx, mut rx, h, _stx) = healthy_switch().await;
        let mut last = None;
        while let Ok(u) = rx.try_recv() {
            last = Some(update(u));
        }
        assert_eq!(last.unwrap().state, HealthState::Healthy);
        let before = chk.starts.lock().unwrap().len();
        chk.down.store(true, Ordering::SeqCst);
        let at = Instant::now();
        link.recheck.send(report());
        tokio::time::sleep(Duration::from_secs(10)).await;
        h.abort();
        let starts = chk.starts.lock().unwrap()[before..].to_vec();
        assert!(starts.len() >= 4, "{starts:?}");
        assert_eq!(starts[0], at);
        assert_eq!(starts[1] - starts[0], Duration::from_millis(210));
        assert_eq!(starts[2] - starts[1], Duration::from_millis(210));
        let gap = starts[3] - starts[2] - Duration::from_millis(10);
        assert!(
            gap >= Duration::from_millis(4500) && gap <= Duration::from_millis(5500),
            "{gap:?}"
        );
        let mut states = Vec::new();
        while let Ok(u) = rx.try_recv() {
            states.push(update(u).state);
        }
        assert_eq!(
            &states[..3],
            &[
                HealthState::Healthy,
                HealthState::Healthy,
                HealthState::Unhealthy
            ]
        );
        // The healthy -> unhealthy transition is announced once.
        let Ok(PeerOut::Down(d)) = drx.try_recv() else {
            panic!("the failure is announced");
        };
        assert_eq!(
            (&*d.service, d.backend.as_str(), d.reason.as_str()),
            ("a", "10.0.0.11:8080", "connection refused")
        );
        assert!(drx.try_recv().is_err());
    }

    /// A run whose checks neither pass nor make the backend unhealthy (here
    /// every result is `error`) stops after `fall` checks.
    #[tokio::test(start_paused = true)]
    async fn run_stops_after_fall_checks() {
        let (chk, link, mut drx, _rx, h, _stx) = healthy_switch().await;
        let before = chk.starts.lock().unwrap().len();
        chk.error.store(true, Ordering::SeqCst);
        let at = Instant::now();
        link.recheck.send(report());
        tokio::time::sleep(Duration::from_secs(7)).await;
        h.abort();
        let starts = chk.starts.lock().unwrap()[before..].to_vec();
        assert!(starts.len() >= 4, "{starts:?}");
        assert_eq!(starts[0], at);
        assert_eq!(starts[1] - starts[0], Duration::from_millis(210));
        assert_eq!(starts[2] - starts[1], Duration::from_millis(210));
        let gap = starts[3] - starts[2] - Duration::from_millis(10);
        assert!(
            gap >= Duration::from_millis(4500) && gap <= Duration::from_millis(5500),
            "{gap:?}"
        );
        assert!(drx.try_recv().is_err());
    }

    /// A run stops at the first `up`; a report during the cooldown that
    /// follows is ignored.
    #[tokio::test(start_paused = true)]
    async fn run_stops_on_up_and_cooldown_ignores_reports() {
        let (chk, link, mut drx, _rx, h, _stx) = healthy_switch().await;
        let before = chk.starts.lock().unwrap().len();
        let at = Instant::now();
        link.recheck.send(report());
        tokio::time::sleep(Duration::from_secs(1)).await;
        link.recheck.send(report()); // within fall × interval = 15s
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.abort();
        let starts = chk.starts.lock().unwrap()[before..].to_vec();
        assert_eq!(starts, vec![at], "one check, then the normal pace");
        assert!(drx.try_recv().is_err());
    }

    /// `unknown` -> `unhealthy` (just started) is not announced.
    // spectra-scenario: peer-group / Startup failures are not announced
    #[tokio::test(start_paused = true)]
    async fn startup_failures_are_not_announced() {
        let chk = Arc::new(Switch::default());
        chk.down.store(true, Ordering::SeqCst);
        let (_stx, srx) = watch::channel(Settings::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (dtx, mut drx) = peer_channel();
        let link = PeerLink {
            recheck: Arc::new(Recheck::default()),
            peers: Some(hooks(dtx, "10.0.0.5:5302")),
        };
        let h = spawn_backend("a".into(), backend(), chk, 0, srx, tx, link);
        tokio::time::sleep(Duration::from_secs(5)).await;
        h.abort();
        let mut last = None;
        while let Ok(u) = rx.try_recv() {
            last = Some(update(u));
        }
        assert_eq!(last.unwrap().state, HealthState::Unhealthy);
        assert!(drx.try_recv().is_err());
    }
}
