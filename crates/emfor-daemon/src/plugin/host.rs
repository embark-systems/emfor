//! [`PluginHost`]: runs one plugin process, routes answers to requests by
//! id, logs its stderr, and restarts it with backoff when it exits or stops
//! answering.

use std::collections::HashMap;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::protocol::{PROTOCOL, Request, Response};
use crate::checker::escape_unprintable;
use crate::live::PluginStatus;

/// How long a plugin has to answer the handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stopping plugin has to exit after its stdin is closed.
pub const STOP_GRACE: Duration = Duration::from_secs(2);
/// First restart delay; doubles per consecutive failure.
const BACKOFF_START: Duration = Duration::from_secs(1);
/// Longest restart delay.
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Uptime after which the restart delay goes back to [`BACKOFF_START`].
const BACKOFF_RESET_AFTER: Duration = Duration::from_secs(30);
/// Longest line read from a plugin's stdout or stderr, in bytes; no more
/// than this is buffered for one line.
pub const LINE_LIMIT: usize = 65536;
/// Longest stderr line logged, in characters.
const STDERR_LINE_CHARS: usize = 1000;
/// How long to keep routing answers the plugin wrote just before it exited.
const EXIT_DRAIN: Duration = Duration::from_millis(100);
/// Lines of one stream (stderr, or invalid stdout lines) of one plugin
/// process logged in a burst before the rate limit applies.
pub const LOG_BURST: u32 = 100;
/// Lines of one stream logged per second once the burst is used up.
pub const LOG_PER_SECOND: u32 = 10;
/// Requests in a row whose callers gave up waiting, with no answer to any
/// request in between, after which a running plugin counts as stuck and is
/// restarted.
pub const STALL_UNANSWERED: u32 = 3;

/// Requests waiting to be written to a plugin's stdin. A plugin that stops
/// reading it blocks the writes; further requests then fail at once
/// ([`CallError::Busy`]) instead of piling up in memory.
pub const REQUEST_QUEUE: usize = 1024;

/// Delay before the next start after `failures` consecutive failures
/// (1 → 1s, 2 → 2s, 3 → 4s, … capped at 30s).
pub fn restart_delay(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(16);
    (BACKOFF_START * 2u32.pow(exp)).min(BACKOFF_MAX)
}

/// Counts consecutive failures of one plugin.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// Record an exit after `uptime` (zero for a failed start) and return
    /// the delay before the next start.
    pub fn on_exit(&mut self, uptime: Duration) -> Duration {
        if uptime >= BACKOFF_RESET_AFTER {
            self.failures = 0;
        }
        self.failures += 1;
        restart_delay(self.failures)
    }
}

/// Why a request got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// The plugin is not running (crashed and not yet restarted, or stopped).
    Unavailable,
    /// The plugin exited while the request was pending.
    Exited,
    /// [`REQUEST_QUEUE`] requests are already waiting to be written to the
    /// plugin's stdin: it is not reading them.
    Busy,
}

/// Requests waiting for an answer. `closed` is set when the plugin closes
/// stdout, so no request is accepted that could never be answered.
/// `unanswered` counts requests in a row whose callers gave up waiting; any
/// answer resets it, and reaching [`STALL_UNANSWERED`] wakes `stalled`.
#[derive(Default)]
struct Waiters {
    closed: bool,
    map: HashMap<u64, oneshot::Sender<Response>>,
    unanswered: u32,
    stalled: Arc<Notify>,
}

impl Waiters {
    /// Close and drop every waiter; they see [`CallError::Exited`].
    fn close(&mut self) {
        self.closed = true;
        self.map.clear();
    }
}

type Pending = Arc<Mutex<Waiters>>;

fn lock(p: &Pending) -> std::sync::MutexGuard<'_, Waiters> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

/// The running process's request side.
#[derive(Clone)]
struct Conn {
    tx: mpsc::Sender<String>,
    pending: Pending,
    pid: u32,
}

struct Shared {
    name: String,
    command: Vec<String>,
    /// Variables of the daemon's environment the plugin also gets.
    env_pass: Vec<String>,
    conn: Mutex<Option<Conn>>,
    next_id: AtomicU64,
    status: Arc<PluginStatus>,
}

impl Shared {
    fn set_conn(&self, conn: Option<Conn>) {
        self.status.up.store(conn.is_some(), Ordering::Relaxed);
        *self.conn.lock().unwrap_or_else(|e| e.into_inner()) = conn;
    }
}

/// One plugin process and its supervisor.
pub struct PluginHost {
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for PluginHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHost")
            .field("name", &self.shared.name)
            .field("pid", &self.pid())
            .finish()
    }
}

/// A started process before it is handed to the supervisor.
struct Process {
    child: Child,
    conn: Conn,
    /// Finishes when the plugin closes stdout.
    router: JoinHandle<()>,
    /// Finishes when the plugin closes stderr.
    stderr: JoinHandle<()>,
    /// Ends the stderr, stdin and stdout tasks of this process when it is
    /// dropped, whether or not a process that left the group still holds a
    /// pipe open.
    tasks: TaskGuard,
}

/// Aborts the tasks it holds when dropped.
struct TaskGuard(Vec<tokio::task::AbortHandle>);

impl TaskGuard {
    fn abort_all(&self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.abort_all();
    }
}

/// After the process was reaped and its group killed: give the stdout and
/// stderr tasks [`EXIT_DRAIN`] to read what is left in the pipes (the last
/// lines a plugin wrote before it exited), then leave them to the
/// [`TaskGuard`].
async fn drain_tasks(router: &mut JoinHandle<()>, stderr: &mut JoinHandle<()>, tasks: &TaskGuard) {
    // A router that already ended was awaited by the supervisor's select.
    let router_done = router.is_finished();
    let _ = tokio::time::timeout(EXIT_DRAIN, async {
        tokio::join!(
            async {
                if !router_done {
                    let _ = router.await;
                }
            },
            async {
                let _ = stderr.await;
            }
        );
    })
    .await;
    // Not left to the drop: the process is kept through the restart delay.
    tasks.abort_all();
}

impl PluginHost {
    /// Start the plugin and complete the handshake. The error names the
    /// plugin and says what went wrong.
    pub async fn start(name: &str, command: &[String]) -> Result<PluginHost, String> {
        Self::start_with(name, command, &[]).await
    }

    /// [`PluginHost::start`] with the names of the variables of the daemon's
    /// environment that the plugin gets besides the default ones (`env_pass`),
    /// also each time it is restarted.
    pub async fn start_with(
        name: &str,
        command: &[String],
        env_pass: &[String],
    ) -> Result<PluginHost, String> {
        let process = launch(name, command, env_pass).await?;
        let shared = Arc::new(Shared {
            name: name.to_string(),
            command: command.to_vec(),
            env_pass: env_pass.to_vec(),
            conn: Mutex::new(Some(process.conn.clone())),
            next_id: AtomicU64::new(1),
            status: Arc::new(PluginStatus {
                up: true.into(),
                restarts: 0.into(),
            }),
        });
        let (stop, stop_rx) = watch::channel(false);
        let supervisor = tokio::spawn(supervise(shared.clone(), process, stop_rx));
        Ok(PluginHost {
            shared,
            stop,
            supervisor: Mutex::new(Some(supervisor)),
        })
    }

    pub fn name(&self) -> &str {
        &self.shared.name
    }

    pub fn command(&self) -> &[String] {
        &self.shared.command
    }

    pub fn env_pass(&self) -> &[String] {
        &self.shared.env_pass
    }

    /// Up and restart count, for `/metrics`.
    pub fn status(&self) -> Arc<PluginStatus> {
        self.shared.status.clone()
    }

    /// Process id of the running plugin, `None` while it is down.
    pub fn pid(&self) -> Option<u32> {
        self.shared
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|c| c.pid)
    }

    /// Send a request built from a fresh id and wait for its answer. The
    /// caller enforces any timeout; dropping the future forgets the request.
    ///
    /// For callers that do not know how long they wait (tests): every drop
    /// counts as unanswered. Production callers use [`PluginHost::call_waiting`].
    #[doc(hidden)]
    pub async fn call(&self, build: impl FnOnce(u64) -> Request) -> Result<Response, CallError> {
        self.call_waiting(Duration::ZERO, build).await
    }

    /// [`PluginHost::call`] for a caller that gives up after `wait`. A call
    /// dropped before `wait` has passed was cancelled (its task was aborted
    /// by a reload or at shutdown), not abandoned by a plugin that does not
    /// answer, so it does not count towards [`STALL_UNANSWERED`].
    pub async fn call_waiting(
        &self,
        wait: Duration,
        build: impl FnOnce(u64) -> Request,
    ) -> Result<Response, CallError> {
        let (tx, rx) = oneshot::channel();
        let guard = {
            let conn = self.shared.conn.lock().unwrap_or_else(|e| e.into_inner());
            let Some(conn) = conn.as_ref() else {
                return Err(CallError::Unavailable);
            };
            let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
            let line = serde_json::to_string(&build(id)).expect(
                "a Request serializes: it holds only strings, numbers and string-keyed maps",
            ) + "\n";
            {
                let mut waiters = lock(&conn.pending);
                if waiters.closed {
                    return Err(CallError::Unavailable);
                }
                waiters.map.insert(id, tx);
            }
            let guard = PendingGuard {
                pending: Some(conn.pending.clone()),
                id,
                started: Instant::now(),
                // Timers fire a little late, never early: a margin for the
                // clock's granularity, at most half the wait (the shortest
                // check timeout is 10 ms, and a zero wait would count every
                // cancellation).
                wait: wait.saturating_sub(Duration::from_millis(20).min(wait / 2)),
            };
            match conn.tx.try_send(line) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    guard.done();
                    return Err(CallError::Busy);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    guard.done();
                    return Err(CallError::Unavailable);
                }
            }
            guard
        };
        let answer = rx.await.map_err(|_| CallError::Exited);
        guard.done();
        answer
    }

    /// Close the plugin's stdin, wait up to [`STOP_GRACE`] for it to exit,
    /// then kill it. Stops restarts too. Idempotent.
    pub async fn stop(&self) {
        let _ = self.stop.send(true);
        let handle = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }
}

/// Removes a request from the pending map when its caller stops waiting,
/// and counts it as unanswered when it was still pending then.
struct PendingGuard {
    pending: Option<Pending>,
    id: u64,
    started: Instant,
    /// How long the caller waits before it gives up; a drop earlier than
    /// that is a cancellation.
    wait: Duration,
}

impl PendingGuard {
    /// The call finished (answered, or the plugin exited): nothing to count.
    fn done(mut self) {
        if let Some(p) = self.pending.take() {
            lock(&p).map.remove(&self.id);
        }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let Some(p) = self.pending.take() else {
            return;
        };
        let mut waiters = lock(&p);
        if waiters.map.remove(&self.id).is_some()
            && !waiters.closed
            && self.started.elapsed() >= self.wait
        {
            waiters.unanswered += 1;
            if waiters.unanswered == STALL_UNANSWERED {
                waiters.stalled.notify_one();
            }
        }
    }
}

/// Rate limit for the lines one stream of a plugin gets logged: a token
/// bucket holding [`LOG_BURST`] lines, refilled at [`LOG_PER_SECOND`].
/// Lines over the limit are counted and reported in one summary line.
struct LogLimit {
    tokens: f64,
    refilled: Instant,
    suppressed: u64,
}

impl LogLimit {
    fn new() -> LogLimit {
        LogLimit {
            tokens: f64::from(LOG_BURST),
            refilled: Instant::now(),
            suppressed: 0,
        }
    }

    /// Whether one more line may be logged now; counts it as suppressed
    /// when not.
    fn admit(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.refilled).as_secs_f64();
        self.tokens = (self.tokens + elapsed * f64::from(LOG_PER_SECOND)).min(f64::from(LOG_BURST));
        self.refilled = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            self.suppressed += 1;
            false
        }
    }

    /// Log, at `warn`, how many `what` lines were suppressed since the last
    /// summary, if any.
    fn summarize(&mut self, name: &str, what: &str) {
        let n = std::mem::take(&mut self.suppressed);
        if n > 0 {
            tracing::warn!(
                plugin = %name,
                "plugin {name}: suppressed {n} {what} lines (more than {LOG_BURST} at once or {LOG_PER_SECOND} a second)"
            );
        }
    }
}

/// Log the plugin's stderr lines at `info`, rate limited, until end of file.
async fn log_stderr<R: AsyncBufRead + Unpin>(name: &str, mut stderr: R) {
    let mut limit = LogLimit::new();
    loop {
        let line = match read_line_limited(&mut stderr, LINE_LIMIT).await {
            Ok(LineRead::Line(line)) => line,
            Ok(LineRead::TooLong(start)) => {
                if skip_line(&mut stderr).await.is_err() {
                    break;
                }
                start
            }
            Ok(LineRead::Eof) | Err(_) => break,
        };
        if limit.admit() {
            limit.summarize(name, "stderr");
            tracing::info!(plugin = %name, "plugin {}: {}", name, escape_unprintable(&cut(&line, STDERR_LINE_CHARS)));
        }
    }
    limit.summarize(name, "stderr");
}

/// Kill every process left in the plugin's process group `pid` (the plugin
/// is its leader). Called before the plugin is reaped, or right after it was:
/// afterwards the group id may be reused by an unrelated process, so it is
/// never signalled again later.
fn kill_group(pid: u32) {
    // 0 is "no pid known" and would mean the daemon's own group; 1 is init.
    match i32::try_from(pid) {
        Ok(p) if p > 1 => {
            let _ = killpg(Pid::from_raw(p), Signal::SIGKILL);
        }
        _ => {}
    }
}

/// Kills the plugin's process group when a start fails after the process
/// was spawned. Declared after the child, so it runs before the child is
/// dropped (and killed and reaped).
struct GroupGuard(Option<u32>);

impl GroupGuard {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_group(pid);
        }
    }
}

/// The log line for a plugin that answered the handshake; the name and
/// version come from the plugin, so they are escaped.
fn started_line(name: &str, pid: u32, plugin_name: &str, version: &str) -> String {
    format!(
        "plugin {name} started (pid {pid}, {} {})",
        escape_unprintable(plugin_name),
        escape_unprintable(version)
    )
}

fn cut(s: &str, chars: usize) -> String {
    s.chars().take(chars).collect()
}

/// Spawn the process, wire its pipes, and complete the handshake.
async fn launch(name: &str, command: &[String], env_pass: &[String]) -> Result<Process, String> {
    let program = command
        .first()
        .ok_or_else(|| format!("plugin {name}: empty command"))?;
    let mut cmd = Command::new(program);
    crate::child::set_environment(&mut cmd, env_pass);
    cmd.args(&command[1..])
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own process group, so that stopping the plugin also stops
        // the processes it started.
        .process_group(0)
        .kill_on_drop(true);
    crate::child::inherit_stdio_only(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("plugin {name}: cannot run {program}: {e}"))?;
    let pid = child.id().unwrap_or(0);
    let group = GroupGuard(Some(pid));
    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(format!(
            "plugin {name}: cannot connect to its stdin, stdout and stderr"
        ));
    };

    let log_name = name.to_string();
    let mut stderr_task =
        tokio::spawn(async move { log_stderr(&log_name, BufReader::new(stderr)).await });

    let (tx, mut rx) = mpsc::channel::<String>(REQUEST_QUEUE);
    let writer_task = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
        // Dropping stdin here is the plugin's end of file.
    });

    // Any early return below drops the guard and ends both tasks.
    let mut tasks = TaskGuard(vec![stderr_task.abort_handle(), writer_task.abort_handle()]);
    let hello = serde_json::to_string(&Request::Hello { protocol: PROTOCOL })
        .expect("a Request serializes: it holds only strings, numbers and string-keyed maps")
        + "\n";
    // The queue is empty: the hello is the first line.
    let _ = tx.try_send(hello);
    let mut stdout = BufReader::new(stdout);
    // On a failed handshake the plugin's last words on stderr still matter
    // (often the reason it could not start): kill the group, give the
    // stderr task [`EXIT_DRAIN`], and only then let the guard end it.
    let handshake: Result<(String, String), String> = async {
        let first = match tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            read_line_limited(&mut stdout, LINE_LIMIT),
        )
        .await
        {
            Err(_) => {
                return Err(format!(
                    "plugin {name} did not answer the handshake within {}s",
                    HANDSHAKE_TIMEOUT.as_secs()
                ));
            }
            Ok(Ok(LineRead::Line(line))) => line,
            Ok(Ok(LineRead::TooLong(_))) => {
                return Err(format!(
                    "plugin {name} answered the handshake with a line longer than {LINE_LIMIT} bytes"
                ));
            }
            Ok(_) => {
                let status = match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
                    Ok(Ok(s)) => format!(" ({s})"),
                    _ => String::new(),
                };
                return Err(format!("plugin {name} exited before the handshake{status}"));
            }
        };
        let (plugin_name, version) = match serde_json::from_str::<Response>(&first) {
            Ok(Response::Hello {
                protocol,
                name: n,
                version: v,
            }) => {
                if protocol != PROTOCOL {
                    return Err(format!(
                        "plugin {name} speaks protocol {protocol}, emfor speaks protocol {PROTOCOL}"
                    ));
                }
                (n, v)
            }
            _ => {
                return Err(format!(
                    "plugin {name} answered the handshake with \"{}\"",
                    crate::checker::escape_unprintable(&cut(&first, 200))
                ));
            }
        };
        Ok((plugin_name, version))
    }
    .await;
    let (plugin_name, version) = match handshake {
        Ok(v) => v,
        Err(e) => {
            kill_group(pid);
            let _ = tokio::time::timeout(EXIT_DRAIN, &mut stderr_task).await;
            return Err(e);
        }
    };
    tracing::info!(plugin = %name, "{}", started_line(name, pid, &plugin_name, &version));

    let pending: Pending = Arc::default();
    let router_pending = pending.clone();
    let router_name = name.to_string();
    let router = tokio::spawn(async move {
        let mut limit = LogLimit::new();
        loop {
            match read_line_limited(&mut stdout, LINE_LIMIT).await {
                Ok(LineRead::Line(line)) => route(&router_name, &router_pending, &mut limit, &line),
                Ok(LineRead::TooLong(_)) => {
                    // Stop reading: the supervisor sees stdout end, stops the
                    // plugin and restarts it.
                    tracing::warn!(
                        plugin = %router_name,
                        "plugin {router_name} wrote a line longer than {LINE_LIMIT} bytes"
                    );
                    break;
                }
                Ok(LineRead::Eof) | Err(_) => break,
            }
        }
        limit.summarize(&router_name, "invalid stdout");
        lock(&router_pending).close();
    });
    tasks.0.push(router.abort_handle());
    group.disarm();
    Ok(Process {
        child,
        conn: Conn { tx, pending, pid },
        router,
        stderr: stderr_task,
        tasks,
    })
}

/// One line read by [`read_line_limited`].
#[derive(Debug, PartialEq, Eq)]
enum LineRead {
    /// A line without its line feed (and carriage return), or the last
    /// bytes before end of file.
    Line(String),
    /// The line went on past the limit: its first `limit` bytes. The rest of
    /// the line is still unread.
    TooLong(String),
    Eof,
}

/// Read one line, buffering at most `limit` bytes of it.
async fn read_line_limited<R: AsyncBufRead + Unpin>(
    r: &mut R,
    limit: usize,
) -> std::io::Result<LineRead> {
    let text = |mut b: Vec<u8>| {
        if b.last() == Some(&b'\r') {
            b.pop();
        }
        String::from_utf8_lossy(&b).into_owned()
    };
    let mut buf = Vec::new();
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(if buf.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line(text(buf))
            });
        }
        let end = avail.iter().position(|&b| b == b'\n');
        let chunk = &avail[..end.unwrap_or(avail.len())];
        let room = limit - buf.len();
        if chunk.len() > room {
            buf.extend_from_slice(&chunk[..room]);
            r.consume(room);
            return Ok(LineRead::TooLong(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }
        buf.extend_from_slice(chunk);
        match end {
            Some(i) => {
                r.consume(i + 1);
                return Ok(LineRead::Line(text(buf)));
            }
            None => {
                let n = chunk.len();
                r.consume(n);
            }
        }
    }
}

/// Discard input up to and including the next line feed.
async fn skip_line<R: AsyncBufRead + Unpin>(r: &mut R) -> std::io::Result<()> {
    loop {
        let avail = r.fill_buf().await?;
        if avail.is_empty() {
            return Ok(());
        }
        match avail.iter().position(|&b| b == b'\n') {
            Some(i) => {
                r.consume(i + 1);
                return Ok(());
            }
            None => {
                let n = avail.len();
                r.consume(n);
            }
        }
    }
}

/// Fuzzing entry point (`fuzz/fuzz_targets/plugin_line.rs`): handle `line`
/// as a line the plugin wrote to stdout, with a request waiting for id 1.
#[cfg(fuzzing)]
pub fn fuzz_line(line: &str) {
    let pending: Pending = Arc::default();
    let (tx, _rx) = oneshot::channel();
    lock(&pending).map.insert(1, tx);
    route("fuzz", &pending, &mut LogLimit::new(), line);
}

/// The log text for a stdout line that is not a response. Both the line and
/// the parser's error are the plugin's own text (an unknown `type` comes back
/// in the error), so both are cut and written with escapes.
fn invalid_line_message(name: &str, line: &str, error: &serde_json::Error) -> String {
    format!(
        "plugin {name}: ignoring invalid line {:?}: {}",
        cut(line, 200),
        escape_unprintable(&cut(&error.to_string(), 200))
    )
}

/// Deliver one stdout line to the request waiting for it. Invalid lines are
/// logged within `limit`.
fn route(name: &str, pending: &Pending, limit: &mut LogLimit, line: &str) {
    let answer = match serde_json::from_str::<Response>(line) {
        Ok(a) => a,
        Err(e) => {
            if limit.admit() {
                limit.summarize(name, "invalid stdout");
                tracing::warn!(plugin = %name, "{}", invalid_line_message(name, line, &e));
            }
            return;
        }
    };
    let Some(id) = answer.id() else {
        tracing::debug!(plugin = %name, "plugin {name}: ignoring unexpected hello");
        return;
    };
    let waiter = {
        let mut waiters = lock(pending);
        // Any answer, even to a request nobody waits for any more, shows the
        // plugin is still working.
        waiters.unanswered = 0;
        waiters.map.remove(&id)
    };
    match waiter {
        Some(w) => {
            let _ = w.send(answer);
        }
        None => {
            tracing::debug!(plugin = %name, "plugin {name}: ignoring answer to id {id}, nobody is waiting")
        }
    }
}

enum Event {
    Exited(std::io::Result<ExitStatus>),
    StdoutClosed,
    Stalled,
    Stop,
}

/// Watch the process; restart it with backoff when it exits, closes stdout
/// or stops answering ([`STALL_UNANSWERED`]); stop it when asked.
async fn supervise(shared: Arc<Shared>, mut process: Process, mut stop: watch::Receiver<bool>) {
    let name = shared.name.clone();
    let mut backoff = Backoff::default();
    loop {
        let started = Instant::now();
        let stalled = lock(&process.conn.pending).stalled.clone();
        let event = tokio::select! {
            s = process.child.wait() => Event::Exited(s),
            _ = &mut process.router => Event::StdoutClosed,
            _ = stalled.notified() => Event::Stalled,
            _ = stop.changed() => Event::Stop,
        };
        shared.set_conn(None);
        let pid = process.conn.pid;
        match event {
            Event::Stop => {
                let pending = process.conn.pending.clone();
                drop(process.conn); // closes stdin once the writer drains
                finish(&mut process.child, pid).await;
                drain_tasks(&mut process.router, &mut process.stderr, &process.tasks).await;
                lock(&pending).close();
                return;
            }
            Event::Stalled => {
                tracing::warn!(
                    plugin = %name,
                    "plugin {name} stopped answering: {STALL_UNANSWERED} requests in a row got no answer"
                );
                kill_group(pid);
                let _ = process.child.start_kill();
                let status = process.child.wait().await;
                drain_tasks(&mut process.router, &mut process.stderr, &process.tasks).await;
                log_exit(&name, status);
            }
            Event::StdoutClosed => {
                kill_group(pid);
                let _ = process.child.start_kill();
                let status = process.child.wait().await;
                drain_tasks(&mut process.router, &mut process.stderr, &process.tasks).await;
                log_exit(&name, status);
            }
            Event::Exited(status) => {
                // What the plugin started may outlive it; it was reaped just
                // now, so its group id is still safe to signal.
                kill_group(pid);
                // Answers written right before exiting may still be in the
                // pipe; let the router deliver them before failing the rest.
                drain_tasks(&mut process.router, &mut process.stderr, &process.tasks).await;
                log_exit(&name, status);
            }
        }
        lock(&process.conn.pending).close();
        let mut delay = backoff.on_exit(started.elapsed());
        process = loop {
            tracing::warn!(plugin = %name, "plugin {name} restarting in {}s", delay.as_secs());
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = stop.changed() => return,
            }
            match launch(&name, &shared.command, &shared.env_pass).await {
                Ok(p) => {
                    shared.status.restarts.fetch_add(1, Ordering::Relaxed);
                    break p;
                }
                Err(e) => {
                    tracing::warn!(plugin = %name, "{e}");
                    delay = backoff.on_exit(Duration::ZERO);
                }
            }
        };
        if *stop.borrow() {
            // Asked to stop while starting: stop the new process too.
            let pid = process.conn.pid;
            let pending = process.conn.pending.clone();
            drop(process.conn);
            finish(&mut process.child, pid).await;
            drain_tasks(&mut process.router, &mut process.stderr, &process.tasks).await;
            lock(&pending).close();
            return;
        }
        shared.set_conn(Some(process.conn.clone()));
    }
}

/// Wait up to [`STOP_GRACE`] for a plugin whose stdin was closed to exit,
/// then kill what is left of its process group, and the plugin if it is
/// still running.
async fn finish(child: &mut Child, pid: u32) {
    let exited = tokio::time::timeout(STOP_GRACE, child.wait()).await.is_ok();
    kill_group(pid);
    if !exited {
        let _ = child.kill().await;
    }
}

fn log_exit(name: &str, status: std::io::Result<ExitStatus>) {
    match status {
        Ok(s) => tracing::warn!(plugin = %name, "plugin {name} exited ({s})"),
        Err(e) => tracing::warn!(plugin = %name, "plugin {name} exited (cannot read status: {e})"),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn lines_are_read_up_to_the_limit() {
        use super::{LineRead, read_line_limited, skip_line};
        let input = [
            b"short\r\n".to_vec(),
            [vec![b'a'; 8], b"\n".to_vec()].concat(),
            [vec![b'b'; 9], b"\nnext\n".to_vec()].concat(),
            b"tail".to_vec(),
        ]
        .concat();
        // A tiny buffer, so lines arrive in several pieces.
        let mut r = tokio::io::BufReader::with_capacity(3, &input[..]);
        let mut next = async || read_line_limited(&mut r, 8).await.unwrap();
        assert_eq!(next().await, LineRead::Line("short".into()));
        assert_eq!(
            next().await,
            LineRead::Line("a".repeat(8)),
            "exactly the limit"
        );
        assert_eq!(
            next().await,
            LineRead::TooLong("b".repeat(8)),
            "one byte over"
        );
        skip_line(&mut r).await.unwrap();
        let mut next = async || read_line_limited(&mut r, 8).await.unwrap();
        assert_eq!(next().await, LineRead::Line("next".into()));
        assert_eq!(
            next().await,
            LineRead::Line("tail".into()),
            "no line feed at the end"
        );
        assert_eq!(next().await, LineRead::Eof);
    }

    use super::*;

    // spectra-scenario: checker-plugins / Crash and recovery / restart delays
    #[test]
    fn restart_delays() {
        assert_eq!(restart_delay(1), Duration::from_secs(1));
        assert_eq!(restart_delay(2), Duration::from_secs(2));
        assert_eq!(restart_delay(3), Duration::from_secs(4));
        assert_eq!(restart_delay(6), Duration::from_secs(30));
        assert_eq!(restart_delay(1000), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn log_limit_allows_a_burst_then_a_rate() {
        let mut l = LogLimit::new();
        for i in 0..LOG_BURST {
            assert!(l.admit(), "line {i} of the burst");
        }
        assert!(!l.admit());
        tokio::time::advance(Duration::from_secs(1)).await;
        for i in 0..LOG_PER_SECOND {
            assert!(l.admit(), "line {i} after a second");
        }
        assert!(!l.admit());
        assert_eq!(l.suppressed, 2);
        // A long pause refills no more than the burst.
        tokio::time::advance(Duration::from_secs(3600)).await;
        for _ in 0..LOG_BURST {
            assert!(l.admit());
        }
        assert!(!l.admit());
    }

    /// The start line shows a plugin's name and version as escapes.
    #[test]
    fn started_line_escapes_hello_text() {
        let line = started_line("p", 7, "evil\r\u{202e}", "1\u{1b}[0m");
        assert_eq!(
            line,
            "plugin p started (pid 7, evil\\r\\u{202e} 1\\u{1b}[0m)"
        );
    }

    /// A stderr line with CR or a bidi override is logged as escapes.
    #[tokio::test]
    #[tracing_test::traced_test]
    async fn stderr_lines_are_escaped() {
        log_stderr("p", "ok\r\u{202e}evil\n".as_bytes()).await;
        assert!(logs_contain("plugin p: ok\\r\\u{202e}evil"));
    }

    /// Spec checker-plugins "Plugin log lines are rate limited".
    // spectra-scenario: checker-plugins / Plugin log lines are rate limited
    #[tokio::test(start_paused = true)]
    #[tracing_test::traced_test]
    async fn stderr_lines_are_rate_limited() {
        let input = "noise\n".repeat(1000);
        log_stderr("p", input.as_bytes()).await;
        logs_assert(|lines: &[&str]| {
            let logged = lines
                .iter()
                .filter(|l| l.contains("plugin p: noise"))
                .count();
            if logged != LOG_BURST as usize {
                return Err(format!("{logged} stderr lines logged"));
            }
            match lines
                .iter()
                .filter(|l| l.contains("plugin p: suppressed 900 stderr lines"))
                .count()
            {
                1 => Ok(()),
                n => Err(format!("{n} summary lines")),
            }
        });
    }

    // spectra-scenario: checker-plugins / Long invalid stdout line
    #[test]
    fn the_parser_error_of_an_invalid_line_is_cut_and_escaped() {
        // An unknown `type` comes back whole in the parser's error: 60000
        // characters, a newline and a right-to-left override.
        let line = format!(r#"{{"type":"a\nb\u202e{}"}}"#, "x".repeat(60_000));
        let error = serde_json::from_str::<Response>(&line).unwrap_err();
        assert!(error.to_string().contains('\n'), "{error}");
        let text = invalid_line_message("p", &line, &error);
        assert!(!text.contains('\n') && !text.contains('\u{202e}'), "{text}");
        assert!(
            text.chars().count() < 1000,
            "{} chars",
            text.chars().count()
        );
        assert!(text.starts_with("plugin p: ignoring invalid line "));
    }

    #[tokio::test(start_paused = true)]
    #[tracing_test::traced_test]
    async fn invalid_stdout_lines_are_rate_limited() {
        let pending: Pending = Arc::default();
        let mut limit = LogLimit::new();
        for _ in 0..1000 {
            route("p", &pending, &mut limit, "garbage");
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        route("p", &pending, &mut limit, "garbage");
        logs_assert(|lines: &[&str]| {
            let logged = lines
                .iter()
                .filter(|l| l.contains("plugin p: ignoring invalid line"))
                .count();
            if logged != LOG_BURST as usize + 1 {
                return Err(format!("{logged} invalid lines logged"));
            }
            match lines
                .iter()
                .filter(|l| l.contains("plugin p: suppressed 900 invalid stdout lines"))
                .count()
            {
                1 => Ok(()),
                n => Err(format!("{n} summary lines")),
            }
        });
    }

    // spectra-scenario: checker-plugins / Crash and recovery / restart delays
    #[test]
    fn backoff_resets_after_long_uptime() {
        let mut b = Backoff::default();
        assert_eq!(b.on_exit(Duration::ZERO), Duration::from_secs(1));
        assert_eq!(b.on_exit(Duration::from_secs(1)), Duration::from_secs(2));
        assert_eq!(b.on_exit(Duration::ZERO), Duration::from_secs(4));
        assert_eq!(b.on_exit(Duration::from_secs(29)), Duration::from_secs(8));
        assert_eq!(b.on_exit(Duration::from_secs(30)), Duration::from_secs(1));
    }
}
