## ADDED Requirements

### Requirement: Skipped start-time store check logs a warning

When the start-time store verification cannot complete because the writer lock could not be acquired for the pre-start check or because the temporary verification copy (`<path>.verify`) could not be created (for example, insufficient disk space or permission denied), the daemon SHALL record the check as skipped with the reason and SHALL log a warning once logging is initialized in `Store::open`, rather than treating the check as silently passed. When the daemon finishes checking and reaches the normal startup path, it SHALL also guard against `SIGHUP` terminating the process before signal handlers are installed.

#### Scenario: Verification copy cannot be created

- **WHEN** an existing store passes the page check and `open_env`, but copying the store to `<path>.verify` fails (for example, ENOSPC or read-only directory)
- **THEN** the daemon keeps the store, logs a warning stating that the exercise part of the start-time store check was skipped with the reason, and continues starting

#### Scenario: Writer lock unavailable during pre-start check

- **WHEN** `verify_existing` cannot acquire the writer lock
- **THEN** the daemon does not treat the store as silently verified; it leaves the store untouched and records a skipped reason

#### Scenario: Reachable damaged pages wording

- **WHEN** an existing store has a reachable data page overwritten with random bytes, zero bytes, or a changed header byte that LMDB does not report
- **THEN** the daemon replaces it at start without ending with `SIGSEGV` or `SIGBUS` (unreachable freed pages are not covered)
