//! Offline, read-only structural page check for an LMDB state store file:
//! `emfor store-check [--path <PATH>] [--config <PATH>]`.
//!
//! Each attempt opens the path once with `emfor_tls::open_regular` (following
//! symlinks, refusing directories and FIFOs without blocking), checks only
//! that opened file handle with [`crate::store_pages::inspect_open_file`], and
//! then compares the file's identity against the file currently at the path.

use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::cli::{write_stderr, write_stdout};
use crate::config;
use crate::store_pages::{CheckOutcome, inspect_open_file};

/// Exit status when both meta pages and all reachable pages pass validation.
pub const EXIT_OK: u8 = 0;
/// Exit status when structural damage or truncation is confirmed.
pub const EXIT_DAMAGED: u8 = 1;
/// Exit status for invalid arguments/config, missing/unreadable/non-regular
/// files, mid-read non-EOF I/O errors, unrecognized formats, or unstable files.
pub const EXIT_FAILURE: u8 = 2;

/// Maximum retries when the file changes during a read.
const MAX_RETRIES: u32 = 3;
/// Pause between retries after a concurrent modification.
const RETRY_PAUSE: Duration = Duration::from_millis(20);
/// Pause before the second check after a `Damaged` outcome, to guard against
/// the window in which a running daemon commits before padding the data file.
const RECONFIRM_PAUSE: Duration = Duration::from_millis(200);

#[derive(Debug, clap::Args)]
pub struct StoreCheckArgs {
    /// Store file to check; ignores `--config` when given.
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,
}

/// File identity compared before reading (from the opened handle) and after
/// reading (from the path, following symlinks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileStamp {
    fn of_metadata(m: &Metadata) -> FileStamp {
        FileStamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
        }
    }

    fn of_path(path: &Path) -> Option<FileStamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileStamp::of_metadata(&m))
    }
}

/// Result of a single attempt against `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Attempt {
    OpenFailed(String),
    Changed,
    Checked(CheckOutcome),
}

/// Read the target path: `--path` wins and skips reading `--config`.
fn target_path(config_path: &Path, args: &StoreCheckArgs) -> Result<PathBuf, String> {
    if let Some(p) = &args.path {
        return Ok(p.clone());
    }
    let cfg = config::load_store(config_path).map_err(|errs| {
        errs.into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    Ok(cfg.path)
}

/// Run one attempt: open `path` with `open_regular`, check that handle with
/// `check`, then compare the opened file's identity with what is currently at
/// `path`.
pub(crate) fn attempt(path: &Path, check: impl FnOnce(&File) -> CheckOutcome) -> Attempt {
    let (file, meta) = match emfor_tls::open_regular(path) {
        Ok(opened) => opened,
        Err(e) => return Attempt::OpenFailed(e.to_string()),
    };
    let before = FileStamp::of_metadata(&meta);
    let outcome = check(&file);
    let after = FileStamp::of_path(path);
    if after != Some(before) {
        return Attempt::Changed;
    }
    Attempt::Checked(outcome)
}

/// Drive attempts according to the spec's retry and second-check rules,
/// returning `(exit_code, line_with_newline, is_stdout)`.
pub(crate) fn run_attempts(
    path: &Path,
    mut make_attempt: impl FnMut() -> Attempt,
    mut sleep: impl FnMut(Duration),
) -> (u8, String, bool) {
    let display = path.display();
    let mut retries = 0;
    let mut rechecking = false;

    loop {
        match make_attempt() {
            Attempt::OpenFailed(msg) => {
                return (
                    EXIT_FAILURE,
                    format!("cannot open store {display}: {msg}\n"),
                    false,
                );
            }
            Attempt::Changed => {
                if retries >= MAX_RETRIES {
                    return (
                        EXIT_FAILURE,
                        format!("{display}: file changed during check; try again\n"),
                        false,
                    );
                }
                retries += 1;
                sleep(RETRY_PAUSE);
            }
            Attempt::Checked(CheckOutcome::Valid) => {
                return (
                    EXIT_OK,
                    format!(
                        "{display}: page check passed (does not guarantee daemon acceptance of schema or values)\n"
                    ),
                    true,
                );
            }
            Attempt::Checked(CheckOutcome::Unrecognized(why)) => {
                return (
                    EXIT_FAILURE,
                    format!("{display}: unrecognized LMDB store: {why}\n"),
                    false,
                );
            }
            Attempt::Checked(CheckOutcome::IoError(why)) => {
                return (
                    EXIT_FAILURE,
                    format!("{display}: read error: {why}\n"),
                    false,
                );
            }
            Attempt::Checked(CheckOutcome::Damaged(why)) => {
                if rechecking {
                    return (EXIT_DAMAGED, format!("{display}: damaged: {why}\n"), false);
                }
                // Wait ~200 ms and re-open; the second check does not count
                // as a retry, and its result is final.
                rechecking = true;
                sleep(RECONFIRM_PAUSE);
            }
        }
    }
}

pub fn main(config_path: &Path, args: &StoreCheckArgs) -> ExitCode {
    let path = match target_path(config_path, args) {
        Ok(p) => p,
        Err(msg) => {
            write_stderr(&format!("{msg}\n"));
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let (code, line, to_stdout) = run_attempts(
        &path,
        || attempt(&path, inspect_open_file),
        std::thread::sleep,
    );
    if to_stdout {
        if let Err(exit) = write_stdout(&line, EXIT_FAILURE) {
            return exit;
        }
    } else {
        write_stderr(&line);
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::store::tests::cfg;

    #[test]
    fn target_path_prefers_explicit_path_over_bad_config() {
        let dir = tempfile::tempdir().unwrap();
        let bad_cfg = dir.path().join("missing.toml");
        let explicit = dir.path().join("state.mdb");
        let args = StoreCheckArgs {
            path: Some(explicit.clone()),
        };
        assert_eq!(target_path(&bad_cfg, &args).unwrap(), explicit);
    }

    // spectra-scenario: state-store / File replaced during the check
    #[test]
    fn file_renamed_during_read_counts_as_changed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state.mdb");
        let replacement = dir.path().join("other.mdb");
        std::fs::write(&target, b"old").unwrap();
        std::fs::write(&replacement, b"new").unwrap();

        let got = attempt(&target, |_| {
            std::fs::rename(&replacement, &target).unwrap();
            CheckOutcome::Valid
        });
        assert_eq!(got, Attempt::Changed);

        // Next attempt opens the replacement file now at the path.
        let mut seen = Vec::new();
        let _ = attempt(&target, |f| {
            use std::io::Read;
            let mut f = f;
            f.read_to_end(&mut seen).unwrap();
            CheckOutcome::Valid
        });
        assert_eq!(seen, b"new");
    }

    // spectra-scenario: state-store / Second check decides after damage
    #[test]
    fn sequence_of_attempts_table() {
        let ok = || Attempt::Checked(CheckOutcome::Valid);
        let bad = || Attempt::Checked(CheckOutcome::Damaged("bad".into()));
        let unrec = || Attempt::Checked(CheckOutcome::Unrecognized("not lmdb".into()));
        let io_err = || Attempt::Checked(CheckOutcome::IoError("EIO".into()));
        let chg = || Attempt::Changed;
        let open_fail = || Attempt::OpenFailed("no such file".into());

        let r = Duration::from_millis(20);
        let c = Duration::from_millis(200);
        type Case<'a> = (&'a str, Vec<Attempt>, u8, bool, Vec<Duration>);
        let cases: Vec<Case<'_>> = vec![
            ("passed", vec![ok()], EXIT_OK, true, vec![]),
            ("changed, passed", vec![chg(), ok()], EXIT_OK, true, vec![r]),
            (
                "changed x3, passed",
                vec![chg(), chg(), chg(), ok()],
                EXIT_OK,
                true,
                vec![r, r, r],
            ),
            (
                "changed x4",
                vec![chg(), chg(), chg(), chg()],
                EXIT_FAILURE,
                false,
                vec![r, r, r],
            ),
            ("not recognized", vec![unrec()], EXIT_FAILURE, false, vec![]),
            ("read error", vec![io_err()], EXIT_FAILURE, false, vec![]),
            (
                "damaged, damaged",
                vec![bad(), bad()],
                EXIT_DAMAGED,
                false,
                vec![c],
            ),
            ("damaged, passed", vec![bad(), ok()], EXIT_OK, true, vec![c]),
            (
                "damaged, not recognized",
                vec![bad(), unrec()],
                EXIT_FAILURE,
                false,
                vec![c],
            ),
            (
                "damaged, read error",
                vec![bad(), io_err()],
                EXIT_FAILURE,
                false,
                vec![c],
            ),
            (
                "damaged, changed, damaged",
                vec![bad(), chg(), bad()],
                EXIT_DAMAGED,
                false,
                vec![c, r],
            ),
            (
                "changed x2, damaged, changed, passed",
                vec![chg(), chg(), bad(), chg(), ok()],
                EXIT_OK,
                true,
                vec![r, r, c, r],
            ),
            (
                "changed x2, damaged, changed x2",
                vec![chg(), chg(), bad(), chg(), chg()],
                EXIT_FAILURE,
                false,
                vec![r, r, c, r],
            ),
            (
                "damaged, path cannot be opened",
                vec![bad(), open_fail()],
                EXIT_FAILURE,
                false,
                vec![c],
            ),
        ];

        let path = Path::new("/tmp/state.mdb");
        for (label, seq, want_code, want_stdout, want_sleeps) in cases {
            let mut iter = seq.into_iter();
            let mut sleeps = Vec::new();
            let (code, line, to_stdout) = run_attempts(
                path,
                || iter.next().expect("unexpected extra attempt"),
                |d| sleeps.push(d),
            );
            assert_eq!(code, want_code, "{label}: {line}");
            assert_eq!(to_stdout, want_stdout, "{label}: {line}");
            assert_eq!(sleeps, want_sleeps, "{label}: unexpected sleep sequence");
            if label == "read error" {
                assert!(line.contains("EIO"), "{label}: {line}");
            }
            assert!(
                iter.next().is_none(),
                "{label}: did not consume all attempts"
            );
        }
    }

    #[test]
    fn check_open_file_smoke() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        drop(Store::open(&c).unwrap());
        let (code, line, to_stdout) =
            run_attempts(&c.path, || attempt(&c.path, inspect_open_file), |_| {});
        assert_eq!(code, EXIT_OK, "{line}");
        assert!(to_stdout);
        assert!(line.contains("page check passed"), "{line}");
    }
}
