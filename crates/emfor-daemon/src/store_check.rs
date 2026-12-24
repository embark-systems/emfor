//! Offline, read-only structural page check for an LMDB state store file:
//! `emfor store-check [--path <PATH>] [--config <PATH>]`.
//!
//! Uses `emfor_tls::open_regular` to open the target once (following symlinks,
//! refusing directories and FIFOs without blocking) and checks that already
//! opened handle with [`crate::store_pages::inspect_open_file`].

use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::cli::write_stdout;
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
/// Pause before re-reading after a `Damaged` outcome, to guard against the
/// window in which a running daemon commits before padding the data file.
const RECONFIRM_PAUSE: Duration = Duration::from_millis(200);

#[derive(Debug, clap::Args)]
pub struct StoreCheckArgs {
    /// Store file to check; ignores `--config` when given.
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,
}

/// File identity compared before and after a read to detect concurrent writes
/// or replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileStamp {
    fn of_file(file: &File) -> Option<FileStamp> {
        let m = file.metadata().ok()?;
        Some(FileStamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
        })
    }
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

/// Format the outcome of checking `file` at `path`, returning
/// `(exit_code, line_with_newline, is_stdout)`.
pub(crate) fn check_open_file(
    file: &File,
    path: &Path,
    retry_pause: Duration,
    reconfirm_pause: Duration,
) -> (u8, String, bool) {
    let display = path.display();
    let mut retries = 0;

    loop {
        let before = FileStamp::of_file(file);
        let outcome = inspect_open_file(file);
        let after = FileStamp::of_file(file);

        // If the file changed while reading, retry before trusting any verdict.
        if before.is_none() || before != after {
            if retries >= MAX_RETRIES {
                return (
                    EXIT_FAILURE,
                    format!("{display}: file changed during check; try again\n"),
                    false,
                );
            }
            retries += 1;
            std::thread::sleep(retry_pause);
            continue;
        }

        match outcome {
            CheckOutcome::Valid => {
                return (
                    EXIT_OK,
                    format!(
                        "{display}: page check passed (does not guarantee daemon acceptance of schema or values)\n"
                    ),
                    true,
                );
            }
            CheckOutcome::Damaged(_why) => {
                std::thread::sleep(reconfirm_pause);
                // Re-read once to guard against commit-before-pad window.
                let confirm_before = FileStamp::of_file(file);
                let confirm = inspect_open_file(file);
                let confirm_after = FileStamp::of_file(file);
                if confirm_before.is_some()
                    && confirm_before == confirm_after
                    && let CheckOutcome::Damaged(why2) = confirm
                {
                    return (EXIT_DAMAGED, format!("{display}: damaged: {why2}\n"), false);
                }
                if retries >= MAX_RETRIES {
                    return (
                        EXIT_FAILURE,
                        format!(
                            "{display}: check result did not stabilize while reading; try again\n"
                        ),
                        false,
                    );
                }
                retries += 1;
                std::thread::sleep(retry_pause);
            }
            CheckOutcome::Unrecognized(why) => {
                return (
                    EXIT_FAILURE,
                    format!("{display}: unrecognized LMDB store: {why}\n"),
                    false,
                );
            }
            CheckOutcome::IoError(why) => {
                return (
                    EXIT_FAILURE,
                    format!("{display}: read error: {why}\n"),
                    false,
                );
            }
        }
    }
}

pub fn main(config_path: &Path, args: &StoreCheckArgs) -> ExitCode {
    let path = match target_path(config_path, args) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let (file, _) = match emfor_tls::open_regular(&path) {
        Ok(opened) => opened,
        Err(e) => {
            eprintln!("cannot open store {}: {e}", path.display());
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let (code, line, to_stdout) = check_open_file(&file, &path, RETRY_PAUSE, RECONFIRM_PAUSE);
    if to_stdout {
        if let Err(exit) = write_stdout(&line, EXIT_FAILURE) {
            return exit;
        }
    } else {
        eprint!("{line}");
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

    #[test]
    fn check_open_file_reports_valid_damaged_and_unrecognized() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        drop(Store::open(&c).unwrap());

        let (f, _) = emfor_tls::open_regular(&c.path).unwrap();
        let (code, line, to_stdout) = check_open_file(&f, &c.path, Duration::ZERO, Duration::ZERO);
        assert_eq!(code, EXIT_OK);
        assert!(to_stdout);
        assert!(line.contains("page check passed"), "{line}");

        let empty = dir.path().join("empty.mdb");
        std::fs::write(&empty, b"").unwrap();
        let (f, _) = emfor_tls::open_regular(&empty).unwrap();
        let (code, line, to_stdout) = check_open_file(&f, &empty, Duration::ZERO, Duration::ZERO);
        assert_eq!(code, EXIT_FAILURE);
        assert!(!to_stdout);
        assert!(line.contains("unrecognized"), "{line}");

        // Truncate valid store to 1 page -> page 0 recognizable -> Damaged (1).
        let bytes = std::fs::read(&c.path).unwrap();
        let psize = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
        let short = dir.path().join("short.mdb");
        std::fs::write(&short, &bytes[..psize]).unwrap();
        let (f, _) = emfor_tls::open_regular(&short).unwrap();
        let (code, line, to_stdout) = check_open_file(&f, &short, Duration::ZERO, Duration::ZERO);
        assert_eq!(code, EXIT_DAMAGED);
        assert!(!to_stdout);
        assert!(line.contains("damaged"), "{line}");
    }
}
