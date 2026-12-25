//! LMDB state store: file layout, writer lock, and low-level access.
//!
//! Layout (format version 2, see `emfor_format`): one data file opened with
//! `MDB_NOSUBDIR` plus `<path>-lock`, the unnamed default database only, UTF-8
//! keys and values. A separate `<path>.writer` file is `flock`ed so that only
//! one daemon writes a given store.
//!
//! Only what the daemon itself just wrote is read as `Str`. Scans and
//! deletions of a whole prefix work on bytes, so one key or value that is
//! not UTF-8 (from a damaged page or another writer) affects only itself.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, Permissions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use heed::types::{Bytes, DecodeIgnore, Str};
use heed::{CommitOrAbort, Database, Env, EnvFlags, EnvOpenOptions, RwTxn, WithoutTls};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{Signal, kill};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, fork};

use crate::config::StoreConfig;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("store is already in use by another emfor daemon: lock file {} is held", .0.display())]
    Locked(PathBuf),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("lmdb: {0}")]
    Lmdb(#[from] heed::Error),
    #[error("{}: {why}", path.display())]
    Truncated { path: PathBuf, why: String },
}

/// Why [`open_env`] failed.
#[derive(Debug)]
enum OpenError {
    Lmdb(heed::Error),
    /// The data file is shorter than LMDB records it; the reason names
    /// both lengths.
    Truncated(String),
}

impl OpenError {
    fn into_store_error(self, path: &Path) -> StoreError {
        match self {
            OpenError::Lmdb(e) => StoreError::Lmdb(e),
            OpenError::Truncated(why) => StoreError::Truncated {
                path: path.to_path_buf(),
                why,
            },
        }
    }
}

impl From<heed::Error> for OpenError {
    fn from(e: heed::Error) -> Self {
        OpenError::Lmdb(e)
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Lmdb(e) => e.fmt(f),
            OpenError::Truncated(why) => f.write_str(why),
        }
    }
}

/// Why a store just opened cannot be read safely, or `None` when its data
/// file is as long as LMDB records it (see [`emfor_format::truncated_store`]).
/// Reads only the meta pages and the length of the file LMDB opened; call it
/// before any read transaction, which would read past the end of a shorter
/// file and end the process with `SIGBUS`.
pub(crate) fn truncation(env: &Env<WithoutTls>) -> heed::Result<Option<String>> {
    // The meta page first, the length after: LMDB writes the data pages a
    // meta page refers to before that meta page, so a length taken later
    // covers them even when the daemon commits in between (`emfor status`
    // opens the store while the daemon writes it).
    let last_page = env.info().last_page_number as u64;
    let page_size = u64::from(env.unnamed_database_stat().page_size);
    let len = env.real_disk_size()?;
    Ok(emfor_format::truncated_store(len, last_page, page_size))
}

pub fn lock_file_path(path: &Path) -> PathBuf {
    suffixed(path, "-lock")
}

pub fn writer_lock_path(path: &Path) -> PathBuf {
    suffixed(path, ".writer")
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Take the exclusive `<path>.writer` lock, creating its file (mode 0600).
/// [`StoreError::Locked`] when another process holds it.
fn take_writer_lock(path: &Path) -> Result<Flock<File>, StoreError> {
    let lock_path = writer_lock_path(path);
    let io = |source| StoreError::Io {
        path: lock_path.clone(),
        source,
    };
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(io)?;
    // A lock file made by an older version follows the umask; tighten it.
    // Best effort: a failure must not stop the start.
    if let Err(e) = lock_file.set_permissions(Permissions::from_mode(0o600)) {
        tracing::warn!("cannot set mode 0600 on {}: {e}", lock_path.display());
    }
    Flock::lock(lock_file, FlockArg::LockExclusiveNonblock).map_err(|(_, errno)| {
        if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN {
            StoreError::Locked(lock_path.clone())
        } else {
            io(std::io::Error::from(errno))
        }
    })
}

/// Exit status of the verification child when LMDB reported damage.
const DAMAGED_EXIT: i32 = 3;

/// Exit status of the verification child when it could not copy or open the
/// temporary verification copy (e.g. no space or permission error).
const SKIPPED_EXIT: i32 = 4;

/// How much CPU time the verification child may use before the store is taken
/// for damaged (a damaged page can also make LMDB loop), plus one second per
/// 20 MiB of the file. CPU time, not time on the clock: a disk that stalls
/// says nothing about the file. The check of an 8000-backend store took about
/// 30 ms (docs/deploy/daemon.md).
pub const VERIFY_LIMIT: Duration = Duration::from_secs(10);

/// The child may take this many times its CPU limit on the clock. After that
/// the check is given up and the daemon starts without its verdict.
const VERIFY_WAIT_FACTOR: u32 = 3;

/// CPU time limit for verifying a store file of `file_len` bytes: `base` plus
/// one second per 20 MiB.
fn verify_cpu_limit(base: Duration, file_len: u64) -> Duration {
    base + Duration::from_secs(file_len / (20 << 20))
}

/// Wall-clock wait limit for a verification child with CPU limit `cpu_limit`.
fn verify_wait_limit(cpu_limit: Duration) -> Duration {
    cpu_limit * VERIFY_WAIT_FACTOR
}

/// What [`verify_existing`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The child opened and read the whole store, or ended with an error that
    /// is not damage (left to [`Store::open`] to report).
    Intact,
    /// The page check failed, or the child reported damage, was ended by a
    /// signal that a damaged page causes, or used up its CPU time. The text
    /// names which.
    Damaged(String),
    /// The check did not come to an end for a reason that says nothing about
    /// the file: the child could not be started, was killed from outside (as
    /// by the kernel when memory runs out) or waited too long for the disk.
    Skipped(String),
}

/// Which file a verdict is about: the one at the path may be replaced before
/// [`Store::open`] takes the writer lock again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileId {
    fn of(path: &Path) -> Option<FileId> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileId {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
        })
    }
}

/// Every verdict of [`verify_existing`] but [`Verdict::Intact`], with the file
/// it is about. [`Store::open`] applies it once it holds the writer lock, and
/// logs it: no log exists yet when the check runs.
static PRE_START: Mutex<BTreeMap<PathBuf, (Verdict, Option<FileId>)>> = Mutex::new(BTreeMap::new());

fn record_pre_start(path: &Path, checked: Option<FileId>, verdict: Verdict) {
    PRE_START
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf(), (verdict, checked));
}

fn take_pre_start(path: &Path) -> Option<(Verdict, Option<FileId>)> {
    PRE_START
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(path)
}

/// How many times [`exercise_on_copy`] rewrites every prefix.
const EXERCISE_ROUNDS: usize = 3;

/// How many small commits follow them.
const EXERCISE_SMALL_COMMITS: usize = 40;

/// Outcome of [`exercise_on_copy`].
#[derive(Debug, PartialEq, Eq)]
enum ExerciseOutcome {
    /// The copy was opened and exercised.
    Done,
    /// The copy could not be made or opened; the reason is not damage.
    Skipped(String),
}

/// Make what the daemon's commits make LMDB do, on a copy of the store so
/// that the file itself is never written: per key prefix, a commit that
/// deletes every key under the prefix and puts them back (as the daemon does
/// with `svc/` at start), a few times over, so that each commit takes pages
/// from the free list the last one filled; then many small commits, as the
/// heartbeat makes. `open_env` reads the tree but never the free list, and
/// some damage ends the process only when a commit searches, deletes from or
/// allocates for a page: an abandoned transaction, and a delete of the whole
/// tree in one go, both missed damage that the daemon's own deletes hit (found
/// by the release test in `tools/store-damage-test.py`).
///
/// Returns `Ok(ExerciseOutcome::Skipped(_))` when the copy cannot be made (no
/// room, no permission) or opened: the check is then skipped, not failed.
fn exercise_on_copy(cfg: &StoreConfig, opened: Opened) -> heed::Result<ExerciseOutcome> {
    // Close the original before the copy is opened.
    drop(opened);
    let copy = suffixed(&cfg.path, ".verify");
    let cleanup = |copy: &Path| {
        let _ = std::fs::remove_file(copy);
        let _ = std::fs::remove_file(lock_file_path(copy));
    };
    cleanup(&copy);
    if let Err(e) = std::fs::copy(&cfg.path, &copy) {
        cleanup(&copy);
        return Ok(ExerciseOutcome::Skipped(format!(
            "cannot copy store to {}: {e}",
            copy.display()
        )));
    }
    let copy_cfg = StoreConfig {
        path: copy.clone(),
        sync: false,
        ..cfg.clone()
    };
    let result = (|| -> heed::Result<ExerciseOutcome> {
        let Opened { env, db, .. } = match open_env(&copy_cfg) {
            Ok(opened) => opened,
            Err(e) => {
                // `open_env` of the original passed; the copy fails only when
                // it was taken while another daemon wrote or cannot be opened.
                return Ok(ExerciseOutcome::Skipped(format!(
                    "cannot open verification copy: {e}"
                )));
            }
        };
        let raw = db.remap_types::<Bytes, Bytes>();
        let pairs: Vec<(Vec<u8>, Vec<u8>)> = {
            let rtxn = env.read_txn()?;
            raw.iter(&rtxn)?
                .map(|item| item.map(|(k, v)| (k.to_vec(), v.to_vec())))
                .collect::<heed::Result<_>>()?
        };
        // The daemon at start deletes every key under a prefix (`svc/`) and
        // writes them again; a scan that deletes the whole tree in one go
        // moves different bytes inside the pages (found by the release test
        // in `tools/store-damage-test.py`). So: per prefix, one commit that
        // deletes the prefix and puts its keys back, a few times over.
        let mut prefixes: Vec<&[u8]> = pairs
            .iter()
            .map(|(k, _)| match k.iter().position(|&b| b == b'/') {
                Some(n) => &k[..=n],
                None => &k[..],
            })
            .collect();
        // `pairs` is sorted by key, so equal prefixes are next to each other.
        prefixes.dedup();
        for _ in 0..EXERCISE_ROUNDS {
            for prefix in &prefixes {
                let mut txn = env.write_txn()?;
                for (key, _) in pairs.iter().filter(|(k, _)| k.starts_with(prefix)) {
                    raw.get(&txn, key)?;
                }
                {
                    let mut range = raw
                        .remap_data_type::<DecodeIgnore>()
                        .prefix_iter_mut(&mut txn, prefix)?;
                    while let Some(item) = range.next() {
                        item?;
                        // SAFETY: no reference into the database is held
                        // across this call.
                        unsafe { range.del_current()? };
                    }
                }
                for (key, value) in pairs.iter().filter(|(k, _)| k.starts_with(prefix)) {
                    raw.put(&mut txn, key, value)?;
                }
                txn.commit()?;
            }
        }
        // Then many small commits, as the heartbeat makes: each frees the
        // few pages it copied and takes some from the free list.
        // A store without a key (made by a start that ended before it wrote
        // one) has nothing to put back, but the heartbeat commits still run.
        for i in 0..EXERCISE_SMALL_COMMITS {
            let mut txn = env.write_txn()?;
            if let Some((key, value)) = pairs.get(i % pairs.len().max(1)) {
                raw.put(&mut txn, key, value)?;
            }
            raw.put(&mut txn, b"meta/heartbeat", i.to_string().as_bytes())?;
            txn.commit()?;
        }
        Ok(ExerciseOutcome::Done)
    })();
    cleanup(&copy);
    result
}

/// Check the pages of the existing store at `cfg.path` (see
/// [`crate::store_pages`]), then open and read it in a forked child, so that
/// a damaged page LMDB does not report (which ends the process with
/// `SIGSEGV` or `SIGBUS`) ends only the child. The child runs [`open_env`],
/// exactly what [`Store::open`] does next. It only reads: the file is never
/// moved here. A verdict other than [`Verdict::Intact`] is remembered for
/// [`Store::open`], which applies it.
///
/// Must be called while the process has no other thread: the child then
/// inherits no lock held by a thread that does not exist in it.
pub fn verify_existing(cfg: &StoreConfig, limit: Duration) -> Verdict {
    // Only the process that holds the writer lock reads a store that nothing
    // else is writing: with another daemon running, the pages (and the copy
    // the child makes) can be half way between two commits and look damaged.
    // That daemon's store is not ours to judge; `Store::open` refuses it
    // with `Locked`. The lock is let go on return, before `Store::open`.
    let _lock = match take_writer_lock(&cfg.path) {
        Ok(lock) => lock,
        Err(e) => {
            let verdict = Verdict::Skipped(format!("writer lock unavailable: {e}"));
            record_pre_start(&cfg.path, FileId::of(&cfg.path), verdict.clone());
            return verdict;
        }
    };
    // Before the check: a file moved over the path while it runs is another
    // one. Nothing here writes the file, so its time stays the same.
    let checked = FileId::of(&cfg.path);
    let verdict = verify_locked(cfg, limit);
    if verdict != Verdict::Intact {
        record_pre_start(&cfg.path, checked, verdict.clone());
    }
    verdict
}

/// [`verify_existing`] with the writer lock held.
fn verify_locked(cfg: &StoreConfig, limit: Duration) -> Verdict {
    // The pages are read from the file, not through LMDB: nothing here can
    // end the process, so no child is needed, and the verdict names the page.
    if let Err(why) = crate::store_pages::check_file(&cfg.path) {
        return Verdict::Damaged(why);
    }
    // A big store must not look like a loop: the limit grows with the file
    // (the child copies it, then rewrites it several times).
    let file_len = std::fs::metadata(&cfg.path).map_or(0, |m| m.len());
    let limit = verify_cpu_limit(limit, file_len);
    wait_for_children();
    // SAFETY: the caller has no other thread (see `verify_existing`), so the
    // child may allocate and take locks freely.
    let pid = match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            // The child holds the writer lock too, so it must end by itself
            // when the parent is gone and it loops.
            limit_cpu_time(limit);
            let code = match open_env(cfg) {
                Err(e) if is_damage(&e) => DAMAGED_EXIT,
                Ok(opened) => match exercise_on_copy(cfg, opened) {
                    Err(e) if is_exercise_damage(&e) => DAMAGED_EXIT,
                    Ok(ExerciseOutcome::Skipped(_)) => SKIPPED_EXIT,
                    _ => 0,
                },
                // Includes errors that are not damage, such as a permission
                // error: `Store::open` reports those as it always did.
                _ => 0,
            };
            // SAFETY: the child's whole job is done; skip atexit handlers
            // and destructors that belong to the parent's state.
            unsafe { libc::_exit(code) }
        }
        Ok(ForkResult::Parent { child }) => child,
        Err(e) => return Verdict::Skipped(format!("cannot start it: {e}")),
    };
    let wait = verify_wait_limit(limit);
    let start = Instant::now();
    let verdict = loop {
        match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
            Ok(status) => {
                if let Some(verdict) = judge(status, limit) {
                    break verdict;
                }
            }
            Err(Errno::EINTR) => continue,
            Err(e) => break Verdict::Skipped(format!("its result is lost: {e}")),
        }
        if start.elapsed() >= wait {
            let _ = kill(pid, Signal::SIGKILL);
            let _ = waitpid(pid, None);
            break Verdict::Skipped(format!("it did not finish in {wait:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // A child ended by a signal leaves its copy behind.
    let copy = suffixed(&cfg.path, ".verify");
    let _ = std::fs::remove_file(&copy);
    let _ = std::fs::remove_file(lock_file_path(&copy));
    verdict
}

/// The verdict of a verification child with CPU limit `limit` that is in
/// `status`; `None` while it runs.
fn judge(status: WaitStatus, limit: Duration) -> Option<Verdict> {
    use Signal::{SIGABRT, SIGBUS, SIGFPE, SIGILL, SIGSEGV, SIGTRAP, SIGXCPU};
    match status {
        WaitStatus::Exited(_, DAMAGED_EXIT) => {
            Some(Verdict::Damaged("LMDB reported damage".into()))
        }
        WaitStatus::Exited(_, SKIPPED_EXIT) => Some(Verdict::Skipped(
            "cannot copy or open the verification copy".into(),
        )),
        WaitStatus::Exited(..) => Some(Verdict::Intact),
        WaitStatus::Signaled(_, SIGXCPU, _) => Some(Verdict::Damaged(format!(
            "the check did not finish in {limit:?} of CPU time"
        ))),
        // What reading a damaged page ends in: an access outside the map, or
        // an assertion of LMDB.
        WaitStatus::Signaled(
            _,
            sig @ (SIGSEGV | SIGBUS | SIGABRT | SIGILL | SIGFPE | SIGTRAP),
            _,
        ) => Some(Verdict::Damaged(format!("the check ended with {sig}"))),
        // Sent from outside, as `SIGKILL` when memory runs out.
        WaitStatus::Signaled(_, sig, _) => Some(Verdict::Skipped(format!("it was ended by {sig}"))),
        _ => None,
    }
}

/// Let `waitpid` see how a child ended. A parent process that ignores
/// `SIGCHLD` passes that on through `exec`, and the kernel then drops the exit
/// status of every child.
fn wait_for_children() {
    // SAFETY: `sigaction` fills `old`, which is valid when it returns 0;
    // setting the default action of a signal has no other precondition.
    unsafe {
        let mut old = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        if libc::sigaction(libc::SIGCHLD, std::ptr::null(), old.as_mut_ptr()) == 0
            && old.assume_init().sa_sigaction == libc::SIG_IGN
        {
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        }
    }
}

/// End this process with `SIGXCPU` once it has used `limit` of CPU time
/// (whole seconds, at least one). Best effort: without it the parent stops
/// waiting after a while. Calls only async-signal-safe functions.
fn limit_cpu_time(limit: Duration) {
    // SAFETY: `getrlimit` fills `r`, which is valid when it returns 0; the
    // other calls take plain values.
    unsafe {
        // Ignored signals stay ignored through `exec`.
        libc::signal(libc::SIGXCPU, libc::SIG_DFL);
        let mut r = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        if libc::getrlimit(libc::RLIMIT_CPU, r.as_mut_ptr()) == 0 {
            let mut r = r.assume_init();
            r.rlim_cur = r.rlim_max.min(limit.as_secs().max(1) as libc::rlim_t);
            libc::setrlimit(libc::RLIMIT_CPU, &r);
        }
    }
}

pub struct Store {
    env: Env<WithoutTls>,
    db: Database<'static, Str, Str>,
    /// LMDB's data file, to keep it as long as LMDB records it (see
    /// [`pad`]).
    data: File,
    path: PathBuf,
    _writer_lock: Flock<File>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &self.path).finish()
    }
}

impl Store {
    /// Take the writer lock, then open (or create) the LMDB file.
    pub fn open(cfg: &StoreConfig) -> Result<Store, StoreError> {
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| StoreError::Io { path, source }
        };
        let writer_lock = take_writer_lock(&cfg.path)?;

        // What the check before start (see `verify_existing`) found. A
        // damaged file is moved only now, with the writer lock held, so a
        // store another daemon is using is never taken away; and only when it
        // is still the file that was checked.
        match take_pre_start(&cfg.path) {
            Some((Verdict::Damaged(why), checked)) if checked == FileId::of(&cfg.path) => {
                match set_aside(&cfg.path) {
                    Ok(corrupt) => tracing::warn!(
                        "state store {} is damaged ({why}); moved it to {} and starting with an empty store",
                        cfg.path.display(),
                        corrupt.display()
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io(&cfg.path)(e)),
                }
            }
            Some((Verdict::Damaged(why), _)) => tracing::warn!(
                "state store {} was damaged ({why}) but changed since it was checked; using it as it is now",
                cfg.path.display()
            ),
            Some((Verdict::Skipped(why), _)) => tracing::warn!(
                "could not check state store {} for damage ({why}); using it unchecked",
                cfg.path.display()
            ),
            Some((Verdict::Intact, _)) | None => {}
        }
        let Opened { env, db, data } = match open_env(cfg) {
            Err(e) if is_damage(&e) => {
                let corrupt = set_aside(&cfg.path).map_err(io(&cfg.path))?;
                tracing::warn!(
                    "state store {} is damaged ({e}); moved it to {} and starting with an empty store",
                    cfg.path.display(),
                    corrupt.display()
                );
                open_env(cfg).map_err(|e| e.into_store_error(&cfg.path))?
            }
            r => r.map_err(|e| e.into_store_error(&cfg.path))?,
        };
        std::fs::set_permissions(&cfg.path, Permissions::from_mode(cfg.file_mode))
            .map_err(io(&cfg.path))?;
        let lmdb_lock = lock_file_path(&cfg.path);
        std::fs::set_permissions(&lmdb_lock, Permissions::from_mode(cfg.lock_file_mode))
            .map_err(io(&lmdb_lock))?;

        let store = Store {
            env,
            db,
            data,
            path: cfg.path.clone(),
            _writer_lock: writer_lock,
        };
        // Applications may have kept the store open across a daemon restart,
        // and with it slots of readers that died since.
        store.log_stale_readers()?;
        Ok(store)
    }

    /// Free the reader slots of processes that exited during a read
    /// transaction (killed in the middle of a lookup). LMDB frees them only
    /// when asked: until then each one pins the snapshot it was reading, no
    /// page freed after it can be reused, and the file grows to `map_size`.
    /// Returns how many slots were freed.
    pub fn clear_stale_readers(&self) -> heed::Result<usize> {
        self.env.clear_stale_readers()
    }

    /// Bytes in use (every page up to the last one used) and the map size.
    /// Commits fail with `MDB_MAP_FULL` when the first reaches the second.
    pub fn usage(&self) -> (u64, u64) {
        let info = self.env.info();
        let page = u64::from(self.env.unnamed_database_stat().page_size);
        (
            (info.last_page_number as u64)
                .saturating_add(1)
                .saturating_mul(page),
            info.map_size as u64,
        )
    }

    /// [`Store::clear_stale_readers`], logging a warning when any were freed.
    pub fn log_stale_readers(&self) -> heed::Result<usize> {
        let n = self.clear_stale_readers()?;
        if n > 0 {
            tracing::warn!(
                "freed {n} store reader slot(s) left by processes that exited during a lookup"
            );
        }
        Ok(n)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run `f` in one write transaction and commit it.
    pub fn write<R>(
        &self,
        f: impl FnOnce(&mut RwTxn, &Database<Str, Str>) -> heed::Result<R>,
    ) -> heed::Result<R> {
        let mut wtxn = self.env.write_txn()?;
        let r = f(&mut wtxn, &self.db)?;
        wtxn.commit()?;
        // The commit is done whatever happens here: a failure only leaves
        // clients opening the store now to refuse it, until the next commit.
        if let Err(e) = pad(&self.env, &self.data) {
            tracing::warn!(
                "cannot extend store {} to the length LMDB records: {e}",
                self.path.display()
            );
        }
        Ok(r)
    }

    pub fn get(&self, key: &str) -> heed::Result<Option<String>> {
        let rtxn = self.env.read_txn()?;
        Ok(self.db.get(&rtxn, key)?.map(str::to_string))
    }

    /// Every key starting with `prefix` and its value, from one read
    /// transaction. A value that is not UTF-8 is `None`, for the caller to
    /// discard; a key that is not UTF-8 is logged and left out, since no
    /// caller could name it.
    pub fn prefix(&self, prefix: &str) -> heed::Result<BTreeMap<String, Option<String>>> {
        let rtxn = self.env.read_txn()?;
        let raw = self.db.remap_types::<Bytes, Bytes>();
        let mut out = BTreeMap::new();
        for item in raw.prefix_iter(&rtxn, prefix.as_bytes())? {
            let (k, v) = item?;
            let Ok(k) = std::str::from_utf8(k) else {
                tracing::warn!("ignoring store key {} that is not UTF-8", k.escape_ascii());
                continue;
            };
            let v = std::str::from_utf8(v).ok().map(str::to_owned);
            out.insert(k.to_owned(), v);
        }
        Ok(out)
    }

    /// Every key and value, for tests and debugging.
    pub fn dump(&self) -> heed::Result<BTreeMap<String, String>> {
        let rtxn = self.env.read_txn()?;
        let mut out = BTreeMap::new();
        for item in self.db.iter(&rtxn)? {
            let (k, v) = item?;
            out.insert(k.to_string(), v.to_string());
        }
        Ok(out)
    }
}

/// What [`open_env`] opened.
struct Opened {
    env: Env<WithoutTls>,
    db: Database<'static, Str, Str>,
    /// LMDB's data file, for [`pad`].
    data: File,
}

/// Open the LMDB environment and read every key once, so damage anywhere in
/// the file shows up now rather than in the first commit. A data file
/// shorter than LMDB records it is refused before anything is read.
fn open_env(cfg: &StoreConfig) -> Result<Opened, OpenError> {
    let env = unsafe {
        let mut opts = EnvOpenOptions::new().read_txn_without_tls();
        opts.map_size(cfg.map_size);
        opts.max_readers(emfor_format::MAX_READERS);
        let mut flags = EnvFlags::NO_SUB_DIR;
        if !cfg.sync {
            // The store is rebuilt on every start; a commit need not wait
            // for the disk (see `[store] sync`).
            flags |= EnvFlags::NO_SYNC;
        }
        opts.flags(flags);
        // SAFETY: only this daemon writes the file (guarded by the writer
        // lock) and readers only read. A file shorter than LMDB records is
        // refused below before anything is read; one truncated in place
        // while the daemon runs is outside what it can guard against.
        opts.open(&cfg.path)?
    };
    // On error `env` is dropped here, closing the file before it is moved.
    // Reading a truncated file would go past its end (`SIGBUS`). Nor can it
    // be extended with zero bytes and read: LMDB reads a zeroed page as a
    // leaf with thousands of entries, past the page (an assertion abort in
    // debug builds). A file LMDB left short only by pages nobody reads,
    // which this daemon pads after every commit, cannot be told apart, so
    // it is moved aside too; only the state history is lost with it.
    if let Some(why) = truncation(&env)? {
        return Err(OpenError::Truncated(why));
    }
    let data = env.try_clone_inner_file()?;
    let check = || -> heed::Result<Database<'static, Str, Str>> {
        let rtxn = env.read_txn()?;
        // heed 0.23 opens a database in a transaction it then commits, and
        // gives back a handle that outlives that transaction.
        let committed = env.open_databases_and_commit(rtxn, |opener, rtxn| -> heed::Result<_> {
            let db = opener
                .open_database::<Str, Str>(rtxn, None)?
                .expect("LMDB always has the unnamed default database, so opening it returns Some");
            // As raw bytes: only LMDB's own structure is checked here. A key or
            // value that is not UTF-8 is left to whoever reads it
            // (`load_history` discards it with a warning; `svc/*` is deleted
            // and rewritten at start, see `delete_prefix`).
            for item in db.remap_types::<Bytes, Bytes>().iter(rtxn)? {
                item?;
            }
            Ok(CommitOrAbort::<_, ()>::Commit(db))
        })?;
        Ok(committed.unwrap_commit())
    };
    // On error `env` is dropped here, closing the file before it is moved.
    let db = check()?;
    Ok(Opened { env, db, data })
}

/// Extend LMDB's data file `data` with zero bytes to the length LMDB
/// records (`(last page + 1) × page size`) when it is shorter. LMDB does not
/// write pages allocated and freed again within one transaction, yet counts
/// them in its last page number, so a store it commits can end before that;
/// readers, which refuse a store shorter than recorded (see [`truncation`]),
/// would take it for a truncated one. Holds LMDB's write lock, so no commit
/// writes the file meanwhile and it is only ever made longer.
fn pad(env: &Env<WithoutTls>, data: &File) -> heed::Result<()> {
    let txn = env.write_txn()?;
    let recorded = (env.info().last_page_number as u64 + 1)
        .checked_mul(u64::from(env.unnamed_database_stat().page_size));
    if let Some(recorded) = recorded
        && data.metadata()?.len() < recorded
    {
        data.set_len(recorded)?;
    }
    txn.abort();
    Ok(())
}

/// LMDB errors that mean the file itself is damaged, as after a power loss
/// with `MDB_NOSYNC`. `MDB_INVALID` is also what a file that is not LMDB at
/// all gives, which is why the file is moved aside, not deleted. A data
/// file shorter than LMDB records it is damaged too.
fn is_damage_error(e: &heed::Error) -> bool {
    use heed::MdbError;
    matches!(
        e,
        heed::Error::Mdb(MdbError::Corrupted | MdbError::PageNotFound | MdbError::Invalid)
    )
}

/// Whether an error from [`exercise_on_copy`] means the file is damaged.
/// That code does only what is legal on any store, so every LMDB error is a
/// sign of damage (damaged nodes give `MDB_INCOMPATIBLE`, `MDB_BAD_VALSIZE`
/// and more besides the three [`is_damage_error`] names), except the ones
/// that come from the environment: a map or transaction that is too small,
/// too many readers.
fn is_exercise_damage(e: &heed::Error) -> bool {
    use heed::MdbError;
    matches!(e, heed::Error::Mdb(m) if !matches!(
        m,
        MdbError::MapFull | MdbError::TxnFull | MdbError::ReadersFull | MdbError::MapResized
    ))
}

fn is_damage(e: &OpenError) -> bool {
    match e {
        OpenError::Truncated(_) => true,
        OpenError::Lmdb(e) => is_damage_error(e),
    }
}

/// Move a damaged data file to `<path>.corrupt` (replacing an older one)
/// and delete its lock file, so the next open starts a new store.
fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    let corrupt = suffixed(path, ".corrupt");
    std::fs::rename(path, &corrupt)?;
    match std::fs::remove_file(lock_file_path(path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    Ok(corrupt)
}

/// Delete every key starting with `prefix`, whether or not its key and
/// value are UTF-8: neither is decoded.
pub fn delete_prefix(txn: &mut RwTxn, db: &Database<Str, Str>, prefix: &str) -> heed::Result<()> {
    let raw = db.remap_types::<Bytes, DecodeIgnore>();
    let mut iter = raw.prefix_iter_mut(txn, prefix.as_bytes())?;
    while let Some(item) = iter.next() {
        item?;
        // SAFETY: no reference into the database is held across this call.
        unsafe { iter.del_current()? };
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn cfg(dir: &Path) -> StoreConfig {
        StoreConfig {
            path: dir.join("state.mdb"),
            map_size: 4 << 20,
            ..StoreConfig::default()
        }
    }

    #[test]
    fn prefix_returns_only_matching_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&cfg(dir.path())).unwrap();
        store
            .write(|txn, db| {
                db.put(txn, "hist/a", "1")?;
                db.put(txn, "hist/b", "2")?;
                db.put(txn, "svc/a", "3")?;
                db.put(txn, "histx", "4")?;
                Ok(())
            })
            .unwrap();
        let got = store.prefix("hist/").unwrap();
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            [
                ("hist/a".into(), Some("1".into())),
                ("hist/b".into(), Some("2".into()))
            ]
        );
    }

    /// Spec state-store "Writer lock file mode": new and old lock files end 0600.
    /// Not covered: the chmod failure path (it only warns); a failing chmod on
    /// a file we just opened cannot be made in a test without a special fs.
    // spectra-scenario: state-store / Writer lock file mode
    #[test]
    fn writer_lock_file_is_0600() {
        let dir = tempfile::tempdir().unwrap();
        let lock = writer_lock_path(&cfg(dir.path()).path);
        for pre_existing in [false, true] {
            if pre_existing {
                std::fs::remove_file(&lock).unwrap();
                std::fs::write(&lock, "").unwrap();
                std::fs::set_permissions(&lock, Permissions::from_mode(0o644)).unwrap();
            }
            let store = Store::open(&cfg(dir.path())).unwrap();
            let mode = std::fs::metadata(&lock).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "pre_existing={pre_existing}");
            drop(store);
        }
    }

    // spectra-scenario: state-store / Files created on first start
    #[test]
    fn creates_files_with_configured_modes() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let _store = Store::open(&c).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&c.path), 0o640);
        assert_eq!(mode(&dir.path().join("state.mdb-lock")), 0o660);
        assert!(
            std::fs::metadata(&c.path).unwrap().is_file(),
            "single file, not a directory"
        );
    }

    // spectra-scenario: state-store / Existing files get the modes at start
    #[test]
    fn existing_files_get_the_default_modes_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let lock = lock_file_path(&c.path);
        // Files as 0.6 left them: the old defaults.
        let old = StoreConfig {
            file_mode: 0o644,
            lock_file_mode: 0o666,
            ..cfg(dir.path())
        };
        drop(Store::open(&old).unwrap());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&c.path), mode(&lock)), (0o644, 0o666));
        // A start without file_mode and lock_file_mode changes them.
        drop(Store::open(&c).unwrap());
        assert_eq!((mode(&c.path), mode(&lock)), (0o640, 0o660));
    }

    // spectra-scenario: state-store / Modes set explicitly
    #[test]
    fn custom_modes() {
        let dir = tempfile::tempdir().unwrap();
        let c = StoreConfig {
            file_mode: 0o644,
            lock_file_mode: 0o666,
            ..cfg(dir.path())
        };
        let _store = Store::open(&c).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&c.path), 0o644);
        assert_eq!(mode(&lock_file_path(&c.path)), 0o666);
    }

    // spectra-scenario: state-store / Commits do not wait for the disk by default
    // spectra-scenario: state-store / Commits do not wait for the disk by default / sync setting and environment flags
    #[test]
    fn sync_setting_and_environment_flags() {
        for (sync, no_sync) in [(None, true), (Some(false), true), (Some(true), false)] {
            let dir = tempfile::tempdir().unwrap();
            let mut c = cfg(dir.path());
            if let Some(s) = sync {
                c.sync = s;
            }
            let store = Store::open(&c).unwrap();
            let flags = store.env.get_flags().unwrap();
            assert_eq!(
                flags & EnvFlags::NO_SYNC.bits() != 0,
                no_sync,
                "sync = {sync:?}"
            );
        }
    }

    #[test]
    fn opens_with_more_reader_slots() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&cfg(dir.path())).unwrap();
        assert_eq!(store.env.max_readers(), emfor_format::MAX_READERS);
    }

    /// Not a test by itself: run by `frees_slots_of_killed_readers` in a
    /// child process, which it kills while the read transaction is open.
    #[test]
    fn reader_child() {
        let Some(path) = std::env::var_os("EMFOR_TEST_READER_CHILD") else {
            return;
        };
        let env = unsafe {
            let mut opts = EnvOpenOptions::new().read_txn_without_tls();
            opts.flags(EnvFlags::NO_SUB_DIR | EnvFlags::READ_ONLY);
            // SAFETY: read-only; the parent test owns the file.
            opts.open(path).unwrap()
        };
        let _txn = env.read_txn().unwrap();
        println!("reader holds a transaction");
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn frees_slots_of_killed_readers() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let store = Store::open(&c).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "store::tests::reader_child", "--nocapture"])
            .env("EMFOR_TEST_READER_CHILD", &c.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        let ready = out
            .lines()
            .map_while(Result::ok)
            .any(|l| l.contains("reader holds a transaction"));
        assert!(ready, "child did not start its read transaction");
        assert_eq!(store.clear_stale_readers().unwrap(), 0, "child still alive");

        child.kill().unwrap(); // SIGKILL: the slot is never released
        child.wait().unwrap();
        assert_eq!(store.clear_stale_readers().unwrap(), 1);
        assert_eq!(store.clear_stale_readers().unwrap(), 0);
    }

    /// Write a store with some keys, close it, damage it with `damage`
    /// (given the file and the page size), and open it again.
    fn reopen_damaged(damage: impl FnOnce(&mut std::fs::File, u64)) -> (tempfile::TempDir, Store) {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let page = {
            let store = Store::open(&c).unwrap();
            store
                .write(|txn, db| {
                    for i in 0..200 {
                        db.put(txn, &format!("svc/{i}"), &"x".repeat(100))?;
                    }
                    Ok(())
                })
                .unwrap();
            u64::from(store.env.unnamed_database_stat().page_size)
        };
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&c.path)
            .unwrap();
        damage(&mut f, page);
        f.flush().unwrap();
        drop(f);
        let store = Store::open(&c).unwrap();
        (dir, store)
    }

    fn assert_replaced(dir: &tempfile::TempDir, store: &Store) {
        let path = dir.path().join("state.mdb");
        assert!(dir.path().join("state.mdb.corrupt").exists());
        assert_eq!(store.get("svc/0").unwrap(), None, "a new, empty store");
        store
            .write(|txn, db| db.put(txn, "meta/heartbeat", "1"))
            .unwrap();
        assert_eq!(store.get("meta/heartbeat").unwrap().as_deref(), Some("1"));
        assert!(path.exists());
    }

    // spectra-scenario: state-store / Damaged store after a power loss
    #[test]
    #[tracing_test::traced_test]
    fn zeroed_store_is_replaced() {
        let (dir, store) = reopen_damaged(|f, _| {
            let len = f.metadata().unwrap().len();
            std::io::Write::write_all(f, &vec![0; len as usize]).unwrap();
        });
        assert_replaced(&dir, &store);
        assert!(logs_contain("is damaged"));
        assert!(logs_contain("state.mdb.corrupt"));
    }

    #[test]
    fn store_with_zeroed_data_pages_is_replaced() {
        let (dir, store) = reopen_damaged(|f, page| {
            use std::io::{Seek, SeekFrom, Write};
            let len = f.metadata().unwrap().len();
            // Keep the two meta pages; zero every page they point to.
            f.seek(SeekFrom::Start(2 * page)).unwrap();
            f.write_all(&vec![0; (len - 2 * page) as usize]).unwrap();
        });
        assert_replaced(&dir, &store);
    }

    /// Spec "Damaged store is replaced at start", truncated: reading the
    /// store to check it would end the daemon with `SIGBUS`.
    // spectra-scenario: state-store / Truncated store at start
    #[test]
    #[tracing_test::traced_test]
    fn truncated_store_is_replaced() {
        let (dir, store) = reopen_damaged(|f, page| {
            let len = f.metadata().unwrap().len();
            assert!(len >= 3 * page, "a data page after the two meta pages");
            f.set_len(len - page).unwrap();
        });
        assert_replaced(&dir, &store);
        assert!(logs_contain("truncated"));
        assert!(logs_contain("state.mdb.corrupt"));
    }

    // `verify_existing` forks, which is only safe in a process without other
    // threads (the daemon at its start); the test harness has threads, so
    // the damaged-page scenarios run the real binary: see
    // `damaged_data_page_does_not_end_the_daemon` in tests/daemon.rs.

    // spectra-scenario: state-store / Another daemon's store is not replaced
    #[test]
    fn pre_start_damage_is_not_applied_without_the_writer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let _running = Store::open(&c).unwrap();
        record_pre_start(
            &c.path,
            FileId::of(&c.path),
            Verdict::Damaged("test".into()),
        );
        assert!(matches!(Store::open(&c), Err(StoreError::Locked(_))));
        assert!(!dir.path().join("state.mdb.corrupt").exists());
        assert!(c.path.exists());
    }

    /// A store with one key, closed again.
    fn store_with(c: &StoreConfig, value: &str) {
        let store = Store::open(c).unwrap();
        store.write(|txn, db| db.put(txn, "svc/0", value)).unwrap();
    }

    // spectra-scenario: state-store / Store replaced after the check is kept
    #[test]
    #[tracing_test::traced_test]
    fn pre_start_damage_applies_only_to_the_file_that_was_checked() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let corrupt = dir.path().join("state.mdb.corrupt");
        store_with(&c, "old");
        record_pre_start(
            &c.path,
            FileId::of(&c.path),
            Verdict::Damaged("test".into()),
        );
        // A backup moved over the path before the daemon opens it.
        let backup = StoreConfig {
            path: dir.path().join("backup.mdb"),
            ..c.clone()
        };
        store_with(&backup, "good");
        std::fs::rename(&backup.path, &c.path).unwrap();
        let store = Store::open(&c).unwrap();
        assert_eq!(store.get("svc/0").unwrap().as_deref(), Some("good"));
        assert!(!corrupt.exists());
        assert!(logs_contain("changed since it was checked"));
        drop(store);
        // The verdict is used once, and applies to an unchanged file.
        record_pre_start(
            &c.path,
            FileId::of(&c.path),
            Verdict::Damaged("test".into()),
        );
        let store = Store::open(&c).unwrap();
        assert_eq!(store.get("svc/0").unwrap(), None);
        assert!(corrupt.exists());
    }

    // spectra-scenario: state-store / Check ended from outside keeps the store
    #[test]
    #[tracing_test::traced_test]
    fn a_check_that_did_not_finish_keeps_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        store_with(&c, "kept");
        record_pre_start(
            &c.path,
            FileId::of(&c.path),
            Verdict::Skipped("it was ended by SIGKILL".into()),
        );
        let store = Store::open(&c).unwrap();
        assert_eq!(store.get("svc/0").unwrap().as_deref(), Some("kept"));
        assert!(!dir.path().join("state.mdb.corrupt").exists());
        assert!(logs_contain("for damage (it was ended by SIGKILL)"));
    }

    // spectra-scenario: state-store / Check ended from outside keeps the store
    #[test]
    fn only_signals_a_damaged_page_causes_are_damage() {
        use nix::unistd::Pid;
        let pid = Pid::from_raw(1);
        let limit = Duration::from_secs(10);
        let ended = |sig| judge(WaitStatus::Signaled(pid, sig, false), limit).unwrap();
        for sig in [Signal::SIGSEGV, Signal::SIGBUS, Signal::SIGABRT] {
            assert_eq!(
                ended(sig),
                Verdict::Damaged(format!("the check ended with {sig}"))
            );
        }
        assert_eq!(
            ended(Signal::SIGXCPU),
            Verdict::Damaged("the check did not finish in 10s of CPU time".into())
        );
        for sig in [Signal::SIGKILL, Signal::SIGTERM, Signal::SIGXFSZ] {
            assert_eq!(
                ended(sig),
                Verdict::Skipped(format!("it was ended by {sig}"))
            );
        }
        assert_eq!(judge(WaitStatus::StillAlive, limit), None);
        assert_eq!(
            judge(WaitStatus::Exited(pid, 0), limit),
            Some(Verdict::Intact)
        );
        assert!(matches!(
            judge(WaitStatus::Exited(pid, DAMAGED_EXIT), limit),
            Some(Verdict::Damaged(_))
        ));
        assert!(matches!(
            judge(WaitStatus::Exited(pid, SKIPPED_EXIT), limit),
            Some(Verdict::Skipped(_))
        ));
    }

    #[test]
    fn verify_cpu_and_wait_limits_scale_with_file_size() {
        let base = Duration::from_secs(10);
        let mib20 = 20u64 << 20;
        assert_eq!(verify_cpu_limit(base, 0), base);
        assert_eq!(verify_cpu_limit(base, mib20 - 1), base);
        assert_eq!(verify_cpu_limit(base, mib20), base + Duration::from_secs(1));
        assert_eq!(
            verify_cpu_limit(base, mib20 * 5),
            base + Duration::from_secs(5)
        );
        assert_eq!(verify_wait_limit(base), base * VERIFY_WAIT_FACTOR);
        assert_eq!(
            verify_wait_limit(verify_cpu_limit(base, mib20 * 2)),
            Duration::from_secs(12 * VERIFY_WAIT_FACTOR as u64)
        );
    }

    /// The limit works without the parent, and only for time spent
    /// computing: `sleep` outlives it.
    #[test]
    fn cpu_limit_ends_a_loop_but_not_a_wait() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let run = |script: &str| {
            let mut c = std::process::Command::new("/bin/sh");
            c.args(["-c", script]);
            // SAFETY: `limit_cpu_time` calls only async-signal-safe functions.
            unsafe {
                c.pre_exec(|| {
                    limit_cpu_time(Duration::from_secs(1));
                    Ok(())
                })
            };
            c.spawn().unwrap()
        };
        let mut wait = run("sleep 2");
        let mut spin = run("while :; do :; done");
        assert_eq!(spin.wait().unwrap().signal(), Some(Signal::SIGXCPU as i32));
        assert!(wait.wait().unwrap().success());
    }

    // spectra-scenario: state-store / Another daemon's store is not replaced
    #[test]
    fn check_leaves_a_store_another_daemon_holds_alone() {
        let dir = tempfile::tempdir().unwrap();
        let c = churn_cfg(dir.path());
        {
            let store = Store::open(&c).unwrap();
            for i in 0..20 {
                store.write(|txn, db| churn(i, txn, db)).unwrap();
            }
        }
        // Zero the first data page whose loss the page check finds.
        let good = std::fs::read(&c.path).unwrap();
        let ps = u32::from_le_bytes(good[40..44].try_into().unwrap()) as usize;
        let damaged = (2..good.len() / ps).any(|k| {
            let mut b = good.clone();
            b[k * ps..(k + 1) * ps].fill(0);
            std::fs::write(&c.path, &b).unwrap();
            crate::store_pages::check_file(&c.path).is_err()
        });
        assert!(damaged, "no zeroed page was found damaged");
        let running = take_writer_lock(&c.path).unwrap();
        // With the lock held elsewhere the check returns before it forks (the
        // test harness has threads), records Skipped, and does not judge the file.
        assert!(matches!(
            verify_existing(&c, VERIFY_LIMIT),
            Verdict::Skipped(why) if why.contains("writer lock unavailable")
        ));
        assert!(matches!(
            take_pre_start(&c.path),
            Some((Verdict::Skipped(why), _)) if why.contains("writer lock unavailable")
        ));
        assert!(c.path.exists());
        drop(running);
    }

    #[test]
    fn exercise_on_a_store_without_a_key_does_not_panic() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        // A start that ended after it made the file and before it wrote a key.
        drop(Store::open(&c).unwrap());
        let opened = open_env(&c).unwrap();
        assert_eq!(exercise_on_copy(&c, opened).unwrap(), ExerciseOutcome::Done);
        assert!(!suffixed(&c.path, ".verify").exists());
    }

    /// Commit `i` of a workload after which LMDB leaves the file shorter
    /// than it records now and then: records of varying size added and
    /// deleted again in one transaction. LMDB does not write pages freed
    /// in the transaction that allocated them, yet counts them in its last
    /// page number.
    pub(crate) fn churn(i: u64, txn: &mut RwTxn, db: &Database<Str, Str>) -> heed::Result<()> {
        db.put(txn, "meta/heartbeat", &i.to_string())?;
        let n = 50 + i * 37 % 400;
        let size = 300 + (i * 13 % 3000) as usize;
        for j in 0..n {
            db.put(
                txn,
                &format!("tmp/{j:05}"),
                &"z".repeat(size + j as usize % 50),
            )?;
        }
        for j in 0..n {
            db.delete(txn, &format!("tmp/{j:05}"))?;
        }
        for j in (i % 5..300).step_by(5) {
            db.put(
                txn,
                &format!("svc/{j:04}"),
                &"s".repeat(200 + (i % 9) as usize),
            )?;
        }
        Ok(())
    }

    pub(crate) fn churn_cfg(dir: &Path) -> StoreConfig {
        StoreConfig {
            map_size: 64 << 20,
            ..cfg(dir)
        }
    }

    /// Bytes LMDB records for `env`, and the data file's length.
    fn recorded_and_len(env: &Env<WithoutTls>, path: &Path) -> (u64, u64) {
        let recorded = (env.info().last_page_number as u64 + 1)
            * u64::from(env.unnamed_database_stat().page_size);
        (recorded, std::fs::metadata(path).unwrap().len())
    }

    /// Spec "Damaged store is replaced at start", scenario "Commits keep
    /// the file as long as LMDB records".
    // spectra-scenario: state-store / Commits keep the file as long as LMDB records
    #[test]
    fn commits_keep_the_file_as_long_as_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let c = churn_cfg(dir.path());
        let store = Store::open(&c).unwrap();
        for i in 0..1000 {
            store.write(|txn, db| churn(i, txn, db)).unwrap();
            let (recorded, len) = recorded_and_len(&store.env, &c.path);
            assert!(
                len >= recorded,
                "commit {i}: {len} bytes, LMDB records {recorded}"
            );
        }
    }

    /// Spec "Damaged store is replaced at start", scenario "Store left
    /// short by pages nobody reads is set aside": it cannot be told from a
    /// truncated one without reading past the end.
    // spectra-scenario: state-store / Store left short by pages nobody reads is set aside
    #[test]
    fn short_file_with_unread_pages_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let c = churn_cfg(dir.path());
        {
            // Plain LMDB, as an older daemon wrote the store.
            // SAFETY: only this test opens the file.
            let env = unsafe {
                let mut o = EnvOpenOptions::new().read_txn_without_tls();
                o.map_size(c.map_size);
                o.flags(EnvFlags::NO_SUB_DIR);
                o.open(&c.path).unwrap()
            };
            let db: Database<Str, Str> = env
                .create_databases_and_commit(env.write_txn().unwrap(), |o, w| -> heed::Result<_> {
                    Ok(CommitOrAbort::<_, ()>::Commit(
                        o.create_database::<Str, Str>(w, None)?,
                    ))
                })
                .unwrap()
                .unwrap_commit();
            let mut short = false;
            for i in 0..2000 {
                let mut txn = env.write_txn().unwrap();
                churn(i, &mut txn, &db).unwrap();
                txn.commit().unwrap();
                let (recorded, len) = recorded_and_len(&env, &c.path);
                if len < recorded {
                    short = true;
                    break;
                }
            }
            if !short {
                // Whether the file ends up short depends on the page size
                // and the file system: on macOS (16 KiB pages) this workload
                // never leaves it short, on Linux and FreeBSD it does.
                if cfg!(target_os = "macos") {
                    eprintln!("skipped: this workload does not leave the file short here");
                    return;
                }
                panic!("the workload leaves the file short");
            }
        }
        let store = Store::open(&c).unwrap();
        assert_replaced(&dir, &store);
    }

    #[test]
    fn value_that_is_not_utf8_is_not_damage() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        {
            let store = Store::open(&c).unwrap();
            let raw = store.db.remap_types::<Str, Bytes>();
            let mut txn = store.env.write_txn().unwrap();
            raw.put(&mut txn, "hist/a", &[0xff, 0xfe]).unwrap();
            txn.commit().unwrap();
        }
        let store = Store::open(&c).unwrap();
        assert!(!dir.path().join("state.mdb.corrupt").exists());
        assert!(store.get("hist/a").is_err(), "left to the reader");
    }

    #[test]
    fn healthy_store_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        Store::open(&c)
            .unwrap()
            .write(|txn, db| db.put(txn, "hist/a", "[]"))
            .unwrap();
        let store = Store::open(&c).unwrap();
        assert_eq!(store.get("hist/a").unwrap().as_deref(), Some("[]"));
        assert!(!dir.path().join("state.mdb.corrupt").exists());
    }

    // spectra-scenario: state-store / Second daemon refused
    #[test]
    fn second_writer_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        let _first = Store::open(&c).unwrap();
        let err = Store::open(&c).unwrap_err();
        assert!(matches!(err, StoreError::Locked(_)));
        assert!(
            err.to_string()
                .contains(&format!("{}.writer", c.path.display())),
            "{err}"
        );
    }

    /// Write `value` under `key` as raw bytes, as a damaged or foreign
    /// writer might have.
    pub(crate) fn put_raw(store: &Store, key: &[u8], value: &[u8]) {
        let raw = store.db.remap_types::<Bytes, Bytes>();
        let mut txn = store.env.write_txn().unwrap();
        raw.put(&mut txn, key, value).unwrap();
        txn.commit().unwrap();
    }

    /// A key or value that is not UTF-8 is deleted like any other.
    #[test]
    fn delete_prefix_removes_keys_and_values_that_are_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&cfg(dir.path())).unwrap();
        put_raw(&store, b"svc/a", &[0xff, 0xfe]);
        put_raw(&store, b"svc/\xff", b"1");
        put_raw(&store, b"svc/b", b"2");
        put_raw(&store, b"meta/x", b"3");
        store
            .write(|txn, db| delete_prefix(txn, db, "svc/"))
            .unwrap();
        assert_eq!(
            store.dump().unwrap().into_iter().collect::<Vec<_>>(),
            vec![("meta/x".into(), "3".into())]
        );
    }

    #[test]
    fn write_and_delete_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&cfg(dir.path())).unwrap();
        store
            .write(|txn, db| {
                db.put(txn, "svc/a", "1")?;
                db.put(txn, "svc/b", "2")?;
                db.put(txn, "meta/x", "3")
            })
            .unwrap();
        store
            .write(|txn, db| delete_prefix(txn, db, "svc/"))
            .unwrap();
        assert_eq!(
            store.dump().unwrap().into_iter().collect::<Vec<_>>(),
            vec![("meta/x".into(), "3".into())]
        );
    }
}
