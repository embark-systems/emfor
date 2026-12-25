# state-store Specification

## Purpose

Defines the local LMDB file through which emfor publishes health state to readers on the same host. The layout and record format are a versioned cross-language contract, so every client binding can read it directly and detect when the daemon is no longer running.

## Requirements

### Requirement: LMDB file layout

The daemon SHALL store state in an LMDB environment opened with `MDB_NOSUBDIR` at `[store] path` (default `/var/lib/emfor/state.mdb`), producing one data file and one lock file named `<path>-lock`. It SHALL use only the unnamed default database. Keys and values SHALL be UTF-8 strings. The data file SHALL have the mode `[store] file_mode` (default `0640`) and the lock file the mode `[store] lock_file_mode` (default `0660`): the daemon SHALL set these modes at every start, on files it creates and on files that already exist, so that a daemon restarted with other modes changes the modes of the existing files. The map size SHALL be `[store] map_size` (default `64MiB`), rounded up by config validation to a multiple of 64KiB so that it is a multiple of the system page size, as LMDB requires. `[store] sync` SHALL be a boolean, default `false`: with `false` the environment SHALL be opened with `MDB_NOSYNC`, so a commit does not wait for the disk; with `true` it SHALL be opened without `MDB_NOSYNC`, so every commit is flushed to disk before it completes. Commits SHALL run outside the async worker threads, so a slow disk does not stall the DNS server, the metrics endpoint or the checks.

#### Scenario: Files created on first start

- **WHEN** the daemon starts with `path = "/tmp/t/state.mdb"`, no `file_mode` or `lock_file_mode`, and no existing files
- **THEN** `/tmp/t/state.mdb` and `/tmp/t/state.mdb-lock` exist with modes 0640 and 0660

#### Scenario: Existing files get the modes at start

- **WHEN** `/tmp/t/state.mdb` and `/tmp/t/state.mdb-lock` exist with modes 0644 and 0666, and the daemon starts with `path = "/tmp/t/state.mdb"` and no `file_mode` or `lock_file_mode`
- **THEN** after the start the two files have modes 0640 and 0660

#### Scenario: Modes set explicitly

- **WHEN** the daemon starts with `file_mode = "0644"` and `lock_file_mode = "0666"`
- **THEN** the data file has mode 0644 and the lock file mode 0666

#### Scenario: Commits do not wait for the disk by default

- **WHEN** the daemon opens the store with no `sync` key in `[store]`
- **THEN** the environment flags include `MDB_NOSYNC`

##### Example: sync setting and environment flags

| `[store] sync` | `MDB_NOSYNC` set |
| --- | --- |
| absent | yes |
| `false` | yes |
| `true` | no |


<!-- @trace
source: emfor-store-mode-defaults
updated: 2026-11-21
code:
  - CHANGELOG.md
  - SECURITY.md
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/store.rs
  - docs/deploy/daemon.md
  - docs/manual.zh_TW/03-configuration.md
  - docs/manual.zh_TW/08-operations.md
  - docs/manual/05-configuring.md
  - docs/manual/12-operating.md
  - examples/emfor.toml
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: all_down reflects absence of healthy backends

A service's `all_down` SHALL be `true` exactly when none of its backends is `healthy`, including when backends are `unknown`. The daemon SHALL write the configured `on_all_down` value into the record unchanged; acting on it is the reader's responsibility.

#### Scenario: Startup state is all down

- **WHEN** the daemon has just started and no backend of a service has yet reached `rise`
- **THEN** that service's record has `all_down` true

##### Example: all_down computation

| Backend states | `all_down` |
| --- | --- |
| healthy, unhealthy | false |
| unhealthy, unhealthy | true |
| unknown, unhealthy | true |
| unknown, healthy | false |


<!-- @trace
source: emfor-core
updated: 2026-11-12
code:
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/writer.rs
  - Cargo.toml
  - crates/emfor-daemon/src/cli.rs
  - CLAUDE.md
  - crates/emfor-daemon/src/main.rs
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/Cargo.toml
  - .spectra.yaml
  - crates/emfor-daemon/src/checker/tcp.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/supervisor.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - examples/emfor.toml
  - crates/emfor-format/Cargo.toml
  - crates/emfor-daemon/src/schedule.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Heartbeat and timely state updates

The daemon SHALL update `meta/heartbeat` at least once per second while running. A change of any backend's health state SHALL be committed to the store immediately, without waiting for the next heartbeat; check results already waiting to be written at that moment (up to 1024) SHALL be applied first and committed in the same transaction, so a burst of changes costs one commit and not one each. Changes to `checked_at` or `reason` alone SHALL be committed no later than the next heartbeat. The daemon SHALL run at most one commit at a time. While a commit is in progress, the daemon SHALL keep applying check results, reloads and restarts of check tasks to the state served by its DNS server and `/metrics`, and a commit due meanwhile SHALL start as soon as the one in progress ends, writing every change made since that one started in one transaction; "immediately" above means this when a commit is already in progress. Memory held for changes not yet committed SHALL grow with the number of backends, not with the time a commit takes.

#### Scenario: Heartbeat advances

- **WHEN** a reader reads `meta/heartbeat` twice 2 seconds apart while the daemon runs
- **THEN** the second value is greater than the first

#### Scenario: State change visible before next heartbeat

- **WHEN** a backend changes from `healthy` to `unhealthy`
- **THEN** its new state is readable from the store before the next heartbeat commit

#### Scenario: Slow commit does not hold up the served state

- **GIVEN** a commit that waits for the disk
- **WHEN** a backend's check result changes its state while that commit waits
- **THEN** the DNS server and `/metrics` show the new state at once, no second commit starts while the first waits, and the change is committed by the next commit, which starts when the first ends


<!-- @trace
source: emfor-core
updated: 2026-11-12
code:
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/writer.rs
  - Cargo.toml
  - crates/emfor-daemon/src/cli.rs
  - CLAUDE.md
  - crates/emfor-daemon/src/main.rs
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/Cargo.toml
  - .spectra.yaml
  - crates/emfor-daemon/src/checker/tcp.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/supervisor.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - examples/emfor.toml
  - crates/emfor-format/Cargo.toml
  - crates/emfor-daemon/src/schedule.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Fresh state on every start

On startup the daemon SHALL write `meta/schema_version` and `meta/started_at`, delete every existing `svc/*` key (including keys and values that are not UTF-8), and write a record for every configured service with every backend `unknown`, `checked_at` null, and `reason` null, before running any check. Backend state from a previous run SHALL NOT be reused. The backend state history under `hist/*` is the one exception: it SHALL be kept and pruned as described in "Backend state history".

#### Scenario: Old state discarded

- **WHEN** the store contains `svc/old.svc.emfor` and `svc/api.svc.emfor` with healthy backends from a previous run, and the daemon starts with a config containing only `api.svc.emfor`
- **THEN** `svc/old.svc.emfor` is gone and every backend in `svc/api.svc.emfor` is `unknown`


<!-- @trace
source: emfor-status-history
updated: 2026-11-13
code:
  - docs/deploy/daemon.md
  - crates/emfor-daemon/src/writer.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-daemon/src/status.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Store updates on reload

After a successful reload the daemon SHALL delete records of services no longer configured, write records for new services with all backends `unknown`, and add new backends of existing services as `unknown`. When a service's `check` or `check_options` changed, all its backends SHALL be reset to `unknown` with counters at 0. Backends whose `check` and `check_options` are unchanged SHALL keep their state and counters even when `interval`, `timeout`, `rise`, `fall`, `jitter`, or `on_all_down` changed. A backend keeps its state exactly when its check task keeps running; a backend removed by one reload and added back by a later one is a new backend and SHALL start `unknown`, and no result of its earlier check task SHALL change its record (spec health-checking, "Health state machine with rise and fall").

#### Scenario: Timing change keeps state

- **WHEN** a service with healthy backends has `interval` changed from 2s to 1s and the daemon reloads
- **THEN** its backends remain `healthy`

#### Scenario: Check options change resets state

- **WHEN** an `http` service's `check_options.path` changes from `/` to `/healthz` and the daemon reloads
- **THEN** all of its backends become `unknown`

#### Scenario: Removed service deleted

- **WHEN** service `old.svc.emfor` is removed from the config and the daemon reloads
- **THEN** key `svc/old.svc.emfor` no longer exists


<!-- @trace
source: emfor-core
updated: 2026-11-12
code:
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/writer.rs
  - Cargo.toml
  - crates/emfor-daemon/src/cli.rs
  - CLAUDE.md
  - crates/emfor-daemon/src/main.rs
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/Cargo.toml
  - .spectra.yaml
  - crates/emfor-daemon/src/checker/tcp.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/supervisor.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - examples/emfor.toml
  - crates/emfor-format/Cargo.toml
  - crates/emfor-daemon/src/schedule.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Clean shutdown marks the store stale

On `SIGTERM` or `SIGINT` the daemon SHALL stop all checks, set `meta/heartbeat` to `0`, close the store, and exit with status 0. A signal that arrives during a reload SHALL abandon the reload, without applying it, instead of waiting for it to finish. A signal that arrives while the daemon is still loading its config at start SHALL end the start the same way: the daemon SHALL stop the plugins started so far and exit with status 0 without starting checks.

#### Scenario: Stop during startup

- **WHEN** the daemon receives `SIGTERM` while loading its config at start waits for a plugin's `validate` answer
- **THEN** the daemon exits 0 within about a second, without logging that it started, and no plugin process is left running

#### Scenario: Stop during a reload

- **WHEN** the daemon receives `SIGTERM` while a reload waits for a plugin's `validate` answer
- **THEN** the daemon exits 0 within about a second, the reload is not applied, and no plugin process is left running

#### Scenario: Heartbeat zero after shutdown

- **WHEN** the running daemon receives `SIGTERM`
- **THEN** the process exits 0 and `meta/heartbeat` reads `0`


<!-- @trace
source: emfor-core
updated: 2026-11-12
code:
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/writer.rs
  - Cargo.toml
  - crates/emfor-daemon/src/cli.rs
  - CLAUDE.md
  - crates/emfor-daemon/src/main.rs
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/Cargo.toml
  - .spectra.yaml
  - crates/emfor-daemon/src/checker/tcp.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/supervisor.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - examples/emfor.toml
  - crates/emfor-format/Cargo.toml
  - crates/emfor-daemon/src/schedule.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Single writer per store

Before opening the store the daemon SHALL take an exclusive lock on the file `<path>.writer`. If the lock is already held, the daemon SHALL exit with status 1 and an error message naming that lock file. The daemon SHALL create that file with mode 0600 and SHALL set it to 0600 when it exists with another mode (a failure to do so SHALL be logged at `warn` level and SHALL NOT stop the start), so that a user who is not the daemon's cannot take the lock by opening the file.

#### Scenario: Second daemon refused

- **WHEN** a daemon is running with `[store] path = "/tmp/t/state.mdb"` and a second daemon starts with the same path
- **THEN** the second daemon exits 1 with an error naming `/tmp/t/state.mdb.writer`, and the first keeps running

#### Scenario: Writer lock file mode

- **WHEN** the daemon starts with a store path whose `.writer` file does not exist, or exists with mode 0644
- **THEN** `<path>.writer` has mode 0600 while the daemon runs


<!-- @trace
source: emfor-log-text-and-writer-mode
updated: 2026-11-21
code:
  - CHANGELOG.md
  - crates/emfor-check/src/redis.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/plugin/host.rs
  - crates/emfor-daemon/src/store.rs
  - docs/manual.zh_TW/01-concepts.md
  - docs/manual/03-concepts.md
-->

---
### Requirement: Write failures are surfaced, not fatal

When a store commit fails, the daemon SHALL log the error at `error` level, keep running checks, and retry the pending writes at the next heartbeat tick.

#### Scenario: Map full

- **WHEN** a commit fails with an LMDB map-full error
- **THEN** the daemon logs an `error` naming the failure and continues running

<!-- @trace
source: emfor-core
updated: 2026-11-12
code:
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/writer.rs
  - Cargo.toml
  - crates/emfor-daemon/src/cli.rs
  - CLAUDE.md
  - crates/emfor-daemon/src/main.rs
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/Cargo.toml
  - .spectra.yaml
  - crates/emfor-daemon/src/checker/tcp.rs
  - crates/emfor-daemon/src/checker/mod.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/supervisor.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - examples/emfor.toml
  - crates/emfor-format/Cargo.toml
  - crates/emfor-daemon/src/schedule.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Check latency

For every backend, regardless of the service's `balance`, the daemon SHALL time each check with a monotonic clock from the start of the check to its result. For an `up` result it SHALL set the backend's latency to the measured duration in whole microseconds when the backend has no latency, and otherwise to `round(0.05 * sample + 0.95 * previous)`, computed as `(sample + 19 * previous + 10) / 20` in integer arithmetic. A `down` or `error` result SHALL NOT change the latency. When the backend's state changes to `unhealthy`, its latency SHALL become empty. The latency SHALL be empty when the daemon starts, when a backend is added or reset to `unknown` on reload, and when its check task is started again, and SHALL be kept on reload whenever the backend keeps its state. The daemon SHALL log each up check's raw duration at `debug` level with the service and backend. A change of latency or of `pool` alone SHALL be committed to the store no later than the next heartbeat; a health state change SHALL be committed immediately together with the `pool` recomputed for it. The DNS server and the store SHALL use the same latency and pool values.

#### Scenario: Latency after up checks

- **WHEN** a backend's first three up checks take 1000, 2000 and 2000 microseconds
- **THEN** its `latency_us` is 1000, then 1050, then 1098

#### Scenario: Pool written for a fastest service

- **WHEN** a `fastest` service `api.svc.emfor` has one backend `10.0.0.11:8080` that is healthy with a latency, and it later becomes unhealthy
- **THEN** its record has `"pool":["10.0.0.11:8080"]` while the backend is healthy and `"pool":[]` after it becomes unhealthy, and records of services with other `balance` values have no `pool` key

#### Scenario: Cleared on unhealthy

- **WHEN** a healthy backend with `latency_us` 1200 fails `fall` checks in a row and becomes unhealthy
- **THEN** its `latency_us` is `null`, and after it recovers its first up check of 3000 microseconds sets `latency_us` to 3000

#### Scenario: Down result keeps latency

- **WHEN** a healthy backend with `latency_us` 1200 has one `down` result that does not reach `fall`
- **THEN** its `latency_us` stays 1200

##### Example: smoothing

| Previous latency | Sample (µs) | Result | New latency |
| --- | --- | --- | --- |
| none | 1000 | up | 1000 |
| 1000 | 2000 | up | 1050 |
| 1050 | 2000 | up | 1098 |
| 1098 | 900 | down | 1098 |
| 1098 | 900 | error | 1098 |

<!-- @trace
source: emfor-balance-fastest
updated: 2026-11-12
code:
  - crates/emfor-format/src/lib.rs
  - crates/emfor-daemon/src/select.rs
  - clients/rust/src/select.rs
  - crates/emfor-daemon/src/dns.rs
  - clients/c/README.md
  - crates/emfor-daemon/src/config.rs
  - examples/emfor.toml
  - docs/deploy/dns-resolver.md
  - crates/emfor-daemon/src/checker/mod.rs
  - clients/rust/src/client.rs
  - .spectra.yaml
  - tests/conformance/v1/cases.json
  - crates/emfor-daemon/src/state.rs
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/schedule.rs
  - clients/rust/README.md
  - crates/emfor-daemon/src/live.rs
  - crates/emfor-daemon/src/writer.rs
tests:
  - crates/emfor-daemon/tests/dns.rs
  - tools/emfor-fixture/tests/conformance_data.rs
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Backend state history

The daemon SHALL keep, for every configured service, a key `hist/<service name>` holding the recent health state transitions of its backends. The value SHALL be a JSON object `{"backends":{"<backend id>":[<entry>, ...]}}` whose entry arrays are ordered oldest first; each entry SHALL be `{"at":<Unix ms>,"from":"<state>","to":"<state>","reason":<string or null>}`, where `at` is the `checked_at` of the check that caused the transition, `from` and `to` are `"unknown"`, `"healthy"` or `"unhealthy"`, and `reason` is the backend's `reason` after that check. A backend SHALL keep at most 20 entries; adding a 21st SHALL drop the oldest. A backend with no entries SHALL be absent from `backends`, and a service with no entries SHALL have no `hist/` key.

Only transitions produced by a check result SHALL be recorded; resetting backends to `unknown` on start or because `check` or `check_options` changed SHALL NOT add entries. The `hist/` key SHALL be written in the same transaction as the `svc/` record that carries the transition, and a failed commit SHALL be retried at the next heartbeat with the history as it is in memory at that time.

History SHALL survive a daemon restart. On start the daemon SHALL read every existing `hist/*` key, drop the keys of services that are not configured, the entries of backends that are not configured, and the entries whose `from` or `to` is a state it does not know (left by a newer daemon), and write the result in the same transaction that writes the fresh `svc/*` records. A `hist/` value that does not parse or is not UTF-8 SHALL be logged as a warning and discarded on its own, without keeping the other services' history from loading; a `hist/` key that is not UTF-8 SHALL be logged as a warning and ignored. After a successful reload the daemon SHALL delete `hist/<name>` of each removed service and drop the entries of each removed backend. The `hist/` keys SHALL NOT change `meta/schema_version`; readers that do not know `hist/` keys ignore them.

#### Scenario: Transition recorded with its record

- **WHEN** backend `10.0.0.12:8080` of `api.svc.emfor` turns from healthy to unhealthy after a check that finished at 1762905600123 with reason `connect: Connection refused`
- **THEN** in the same commit that writes `svc/api.svc.emfor`, key `hist/api.svc.emfor` gains the entry `{"at":1762905600123,"from":"healthy","to":"unhealthy","reason":"connect: Connection refused"}` as the last element of `backends["10.0.0.12:8080"]`

#### Scenario: Oldest entry dropped past 20

- **WHEN** a backend already has 20 entries and makes another transition
- **THEN** it still has 20 entries, the oldest one is gone, and the newest is last

##### Example: cap at 20

- **GIVEN** backend `10.0.0.11:8080` with entries whose `at` values are 1 through 20
- **WHEN** a transition with `at` 21 is recorded
- **THEN** its entries have `at` values 2 through 21

#### Scenario: History kept across a restart

- **WHEN** the store holds `hist/api.svc.emfor` with 3 entries for `10.0.0.11:8080` and the daemon restarts with the same config
- **THEN** every backend in `svc/api.svc.emfor` is `unknown` and `hist/api.svc.emfor` still holds those 3 entries

#### Scenario: History pruned on start and reload

- **WHEN** the store holds `hist/old.svc.emfor` and `hist/api.svc.emfor` with entries for `10.0.0.11:8080` and `10.0.0.99:8080`, and the daemon starts with a config holding only `api.svc.emfor` with backend `10.0.0.11:8080`
- **THEN** `hist/old.svc.emfor` is gone and `hist/api.svc.emfor` holds entries only for `10.0.0.11:8080`

#### Scenario: Unparseable history discarded

- **WHEN** `hist/api.svc.emfor` holds `not json` and the daemon starts
- **THEN** the daemon logs a warning naming `hist/api.svc.emfor`, starts normally, and the key holds only transitions recorded after the start

<!-- @trace
source: emfor-status-history
updated: 2026-11-13
code:
  - docs/deploy/daemon.md
  - crates/emfor-daemon/src/writer.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-format/src/lib.rs
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-daemon/src/status.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Metrics listen addresses in the store

When the config has a `[metrics]` table, the daemon SHALL write `meta/metrics_listen` on startup, in the same transaction that writes `meta/started_at`: a JSON array of strings holding the `[metrics] listen` addresses in config order, IPv4 as `<ip>:<port>` and IPv6 as `[<ip>]:<port>`. When the config has no `[metrics]` table, the daemon SHALL delete `meta/metrics_listen` in that transaction. A reload SHALL NOT change the key, because `[metrics] listen` cannot change without a restart. Clients and the DNS server SHALL NOT read the key, and the key SHALL NOT change `meta/schema_version`.

#### Scenario: Metrics table written at start

- **WHEN** the daemon starts with `[metrics] listen = ["127.0.0.1:5301", "[::1]:5301"]`
- **THEN** key `meta/metrics_listen` holds `["127.0.0.1:5301","[::1]:5301"]` once `meta/started_at` is written

#### Scenario: Key from an earlier run removed

- **WHEN** the store holds `meta/metrics_listen` from an earlier run and the daemon starts with a config that has no `[metrics]` table
- **THEN** key `meta/metrics_listen` does not exist once `meta/started_at` is written

<!-- @trace
source: emfor-status-metrics
updated: 2026-11-13
code:
  - crates/emfor-format/src/lib.rs
  - crates/emfor-daemon/src/status.rs
  - crates/emfor-daemon/src/writer.rs
  - docs/deploy/daemon.md
  - crates/emfor-daemon/src/cli.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: DNS listen addresses in the store

When the config has a `[dns]` table, the daemon SHALL write `meta/dns_listen` on startup, in the same transaction that writes `meta/started_at`: a JSON array of strings holding the `[dns] listen` addresses in config order, IPv4 as `<ip>:<port>` and IPv6 as `[<ip>]:<port>`. When the config has no `[dns]` table, the daemon SHALL delete `meta/dns_listen` in that transaction. A reload SHALL NOT change the key, because `[dns] listen` cannot change without a restart. Clients and the DNS server SHALL NOT read the key, and the key SHALL NOT change `meta/schema_version`.

#### Scenario: DNS table written at start

- **WHEN** the daemon starts with `[dns] listen = ["127.0.0.1:5300", "[::1]:5300"]`
- **THEN** key `meta/dns_listen` holds `["127.0.0.1:5300","[::1]:5300"]` once `meta/started_at` is written

#### Scenario: DNS key from an earlier run removed

- **WHEN** the store holds `meta/dns_listen` from an earlier run and the daemon starts with a config that has no `[dns]` table
- **THEN** key `meta/dns_listen` does not exist once `meta/started_at` is written

<!-- @trace
source: emfor-status-dns
updated: 2026-11-13
code:
  - crates/emfor-daemon/src/writer.rs
  - crates/emfor-daemon/src/cli.rs
  - README.md
  - docs/deploy/daemon.md
  - README.zh-TW.md
  - crates/emfor-daemon/src/status.rs
  - crates/emfor-format/src/lib.rs
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Damaged store is replaced at start

When the daemon, while starting, opening the store or reading it before the first check fails with an LMDB error that means the file is damaged (`MDB_CORRUPTED`, `MDB_PAGE_NOTFOUND` or `MDB_INVALID`), or finds right after opening it, before reading any data page, that the data file is shorter than (last page number + 1) × page size as recorded by LMDB (the warning then names the cause as `truncated: <length> bytes, LMDB records <expected> bytes`), it SHALL log a warning naming the store path and the error, rename the data file to `<path>.corrupt` (replacing an existing file of that name), delete `<path>-lock`, and create a new store at `<path>` as on a first start. Backend state history is lost with the damaged file. The writer lock (`<path>.writer`) SHALL be held throughout. Any other open error, and a damaged store found after start, SHALL keep their existing handling (exit 1 at start, a failed commit afterwards). A data file short only by pages nobody reads cannot be told apart from a truncated one without reading past its end, so it SHALL be replaced the same way. After every commit, holding LMDB's write lock, the daemon SHALL extend the data file with zero bytes to (last page number + 1) × page size when it is shorter, so that a store it wrote is never shorter than LMDB records (LMDB does not write pages that were allocated and freed again within one transaction, yet counts them in the last page number). It SHALL never shorten the file. Before the daemon starts any thread and before it opens the store, when the data file exists it SHALL check the pages of the file that the free list and the database reach (each page its own page number, a branch or leaf page with `lower` and `upper` in order, its nodes inside the page and one after another to its end, every child and overflow page inside the file, no page reached twice), and then verify the file in a forked child process that opens it as the daemon does, reads every key and rewrites the keys on a copy of the file (the file itself is not changed); the verdict SHALL be applied only after the writer lock is held. The page check SHALL first compare the length of the file with the length LMDB records, and report a shorter file with the `truncated` cause given above. When the page check fails, or the child ends by a signal that reading a damaged page causes (`SIGSEGV`, `SIGBUS`, `SIGABRT`, `SIGILL`, `SIGFPE` or `SIGTRAP`), reports damage in its exit status, or uses up its limit of CPU time (10 seconds, plus one second per 20 MiB of the file), the daemon SHALL treat the store as damaged and replace it as described above, and the warning SHALL name the child's result. The limit SHALL hold in the child itself, so that a child whose parent died does not keep the writer lock by looping. When the child ends by any other signal (such as `SIGKILL` when memory runs out), has not ended after three times its CPU limit on the clock (such as on a disk that stalls), or cannot be started, that says nothing about the file: the daemon SHALL keep the store, log a warning that it was not checked, and start as before. When the file at the path is not the one that was checked any more (another device, inode, length or modification time) once the daemon holds the writer lock to open it, the daemon SHALL NOT move it aside for the verdict and SHALL log a warning. When the data file does not exist, the daemon SHALL skip the verification. This covers only damage that is already in the file when the daemon starts; damage that happens while the daemon runs keeps its existing handling.

#### Scenario: Damaged store after a power loss

- **WHEN** `/tmp/t/state.mdb` exists but its meta pages are overwritten with zero bytes, and the daemon starts with `path = "/tmp/t/state.mdb"`
- **THEN** the daemon logs a warning containing `/tmp/t/state.mdb`, `/tmp/t/state.mdb.corrupt` holds the damaged file, and the new `/tmp/t/state.mdb` has a fresh heartbeat and a record for every configured service

#### Scenario: Another daemon's store is not replaced

- **WHEN** a daemon is running on `/tmp/t/state.mdb` and a second daemon starts with the same path
- **THEN** the second daemon exits 1 with the writer lock error and `/tmp/t/state.mdb.corrupt` does not exist

#### Scenario: Truncated store at start

- **WHEN** `/tmp/t/state.mdb` holds 200 records and is then cut short by its last page, and the daemon starts with `path = "/tmp/t/state.mdb"`
- **THEN** the daemon does not end with `SIGBUS`; it logs a warning containing `/tmp/t/state.mdb` and `truncated`, `/tmp/t/state.mdb.corrupt` holds the truncated file, and the new store accepts commits

#### Scenario: Commits keep the file as long as LMDB records

- **WHEN** a reader holds an old read transaction and the daemon commits, many times, transactions that each add several hundred records and delete them again
- **THEN** after every commit the data file is at least (last page number + 1) × page size long

#### Scenario: Store left short by pages nobody reads is set aside

- **WHEN** a store written by plain LMDB (as by an older daemon) was left shorter than LMDB records only by pages allocated and freed within one transaction, and the daemon starts with it
- **THEN** the daemon moves it to `<path>.corrupt` and starts with a new store that accepts commits

#### Scenario: Data page overwritten with random bytes

- **WHEN** `/tmp/t/state.mdb` holds a store of about 74 pages and one **reachable** data page is overwritten with random bytes that LMDB does not report as an error, and the daemon starts with `path = "/tmp/t/state.mdb"`
- **THEN** the daemon does not end with `SIGSEGV` or `SIGBUS`; it logs a warning containing `/tmp/t/state.mdb`, `/tmp/t/state.mdb.corrupt` holds the damaged file, `/tmp/t/state.mdb-lock` was deleted before the new store was created, and the new store accepts commits (unreachable freed pages are not covered)

#### Scenario: Data page overwritten with zero bytes

- **WHEN** one **reachable** data page of `/tmp/t/state.mdb` is overwritten with zero bytes and the daemon starts
- **THEN** the daemon does not end with a signal, the damaged file is at `/tmp/t/state.mdb.corrupt`, and the new store accepts commits (unreachable freed pages are not covered)

#### Scenario: One byte of a page header changed

- **WHEN** one byte in the header of a **reachable** data page of `/tmp/t/state.mdb` is changed and the daemon starts
- **THEN** the daemon does not end with a signal, the damaged file is at `/tmp/t/state.mdb.corrupt`, and the new store accepts commits (unreachable freed pages are not covered)

#### Scenario: Intact store is kept

- **WHEN** `/tmp/t/state.mdb` is an intact store and the daemon starts
- **THEN** the verification child exits with status 0, `/tmp/t/state.mdb.corrupt` does not exist, and the daemon opens the existing file

#### Scenario: Check ended from outside keeps the store

- **WHEN** `/tmp/t/state.mdb` is an intact store and the verification child is ended by `SIGKILL`
- **THEN** the daemon logs a warning containing `/tmp/t/state.mdb` and `SIGKILL`, `/tmp/t/state.mdb.corrupt` does not exist, and the daemon opens the existing file

#### Scenario: Store replaced after the check is kept

- **WHEN** the check finds `/tmp/t/state.mdb` damaged and an intact store is moved over it before the daemon opens the store
- **THEN** the daemon logs a warning, `/tmp/t/state.mdb.corrupt` does not exist, and the daemon opens the intact store

#### Scenario: Missing store skips verification

- **WHEN** `/tmp/t/state.mdb` does not exist and the daemon starts
- **THEN** no verification child is started and the daemon creates a new store as on a first start


<!-- @trace
source: emfor-store-verify-at-start
updated: 2026-12-06
code:
  - CHANGELOG.md
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-daemon/src/store.rs
  - crates/emfor-daemon/src/store_pages.rs
  - docs/deploy/daemon.md
  - docs/threat-model.md
  - tools/docker-store-damage.sh
  - tools/store-damage-test.py
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Peer group state in the store

When the config has a `[peers]` table, the daemon SHALL keep the key `meta/peers` holding a JSON object with these fields:

- `listen`: this daemon's `[peers] listen`;
- `members`: an array of `{"addr":<member>,"live":<bool>,"services_off":[<name>, ...]}` for every member other than this daemon, in config order, where `services_off` holds the names of this daemon's services whose service tag is among the tags this daemon keeps for that member (spec peer-group, "Peer heartbeats and liveness"), in byte order of the name, and is empty when it keeps none;
- `digest_mismatch`: an array of `{"service":<name>,"member":<member>}` for every current digest mismatch (spec peer-group), ordered by service name and then member;
- `disagreements`: an array of `{"service":<name>,"backend":<id>,"down":<d>,"fresh":<f>}` for every current disagreement (spec peer-group), ordered by service name and then backend id.
- `services_off`: an array of the names of this daemon's services whose effective `peers` setting is `false` (spec peer-group, "Services left out of the peer group"), in byte order of the name.

Members SHALL be written as in the config (IPv6 as `[addr]:port`). On startup the daemon SHALL write the key in the same transaction that writes `meta/started_at`, with every member `live` false, `digest_mismatch` and `disagreements` empty, and `services_off` from the config; when the config has no `[peers]` table it SHALL delete the key in that transaction. While running, the daemon SHALL compare the content with the last one handed to the writer once per second and, when it changed, write the new content in the next commit. A failed commit SHALL be retried like any other key. Clients and the DNS server SHALL NOT read the key, and the key SHALL NOT change `meta/schema_version`.

#### Scenario: Peer state written at start

- **WHEN** the daemon starts with `[peers] listen = "127.0.0.1:5302"` and `members = ["127.0.0.1:5302", "127.0.0.1:5303"]`
- **THEN** once `meta/started_at` is written, key `meta/peers` holds `{"listen":"127.0.0.1:5302","members":[{"addr":"127.0.0.1:5303","live":false,"services_off":[]}],"digest_mismatch":[],"disagreements":[],"services_off":[]}`

#### Scenario: Peer key from an earlier run removed

- **WHEN** the store holds `meta/peers` from an earlier run and the daemon starts with a config that has no `[peers]` table
- **THEN** key `meta/peers` does not exist once `meta/started_at` is written

#### Scenario: Liveness and disagreement reach the store

- **WHEN** a daemon with `listen = "127.0.0.1:5302"` and `members = ["127.0.0.1:5302", "127.0.0.1:5303", "127.0.0.1:5304"]` sees both other members become live, and backend `127.0.0.1:8080` of `api.svc.emfor` becomes a disagreement with 2 of 3 votes down
- **THEN** within 2 seconds `meta/peers` holds `"members":[{"addr":"127.0.0.1:5303","live":true,"services_off":[]},{"addr":"127.0.0.1:5304","live":true,"services_off":[]}]` and `"disagreements":[{"service":"api.svc.emfor","backend":"127.0.0.1:8080","down":2,"fresh":3}]`

#### Scenario: Services left out are listed

- **WHEN** the daemon runs with `[peers]` and services `web.svc.emfor` and `db.svc.emfor` have `peers = false`, and a reload then sets `peers = true` for `web.svc.emfor`
- **THEN** `meta/peers` holds `"services_off":["db.svc.emfor","web.svc.emfor"]` at start and `"services_off":["db.svc.emfor"]` within 2 seconds after the reload

#### Scenario: Services another member leaves out

- **WHEN** this daemon has the services `api.svc.emfor` and `db.svc.emfor`, and member `127.0.0.1:5303` sends heartbeats with `"off":["a513a047","99e6433f"]` (the tags of `api.svc.emfor` and of `web.svc.emfor`, a service this daemon does not have)
- **THEN** within 2 seconds `meta/peers` holds `{"addr":"127.0.0.1:5303","live":true,"services_off":["api.svc.emfor"]}` in `members`, and within 2 seconds after that member stops being live it holds `{"addr":"127.0.0.1:5303","live":false,"services_off":[]}`

<!-- @trace
source: emfor-peers-off-announce
updated: 2026-11-13
code:
  - examples/emfor.toml
  - crates/emfor-daemon/src/peers/
  - docs/manual/05-configuring.md
  - crates/emfor-daemon/src/status.rs
  - crates/emfor-daemon/src/quorum.rs
  - CHANGELOG.md
  - docs/manual.zh_TW/03-configuration.md
  - docs/manual/12-operating.md
  - docs/manual.zh_TW/01-concepts.md
  - crates/emfor-daemon/src/supervisor.rs
  - docs/manual/03-concepts.md
  - crates/emfor-daemon/src/metrics.rs
  - docs/manual.zh_TW/08-operations.md
  - crates/emfor-daemon/src/writer.rs
tests:
  - crates/emfor-daemon/tests/peers.rs
-->

---
### Requirement: Recovery time in the store

The daemon SHALL set a backend's `recovered_at` to the `checked_at` of the check that turns it from `unhealthy` to `healthy`, and SHALL set it to `null` on every other state transition, including `unknown` to `healthy` and any transition out of `healthy`. Without a transition `recovered_at` SHALL keep its value. The new value SHALL be committed together with the state change. On reload, a backend whose state is kept SHALL keep its `recovered_at`, and a backend that starts again from `unknown` SHALL have `recovered_at` `null`. On startup every backend SHALL have `recovered_at` `null`.

#### Scenario: Recovery recorded

- **WHEN** backend `10.0.0.11:8080` turns from `unhealthy` to `healthy` after a check that finished at 1762905600123
- **THEN** the same commit that writes its `state` `"healthy"` writes `recovered_at` 1762905600123

#### Scenario: First healthy after start is not a recovery

- **WHEN** the daemon starts and backend `10.0.0.11:8080` turns from `unknown` to `healthy`
- **THEN** its `recovered_at` is `null`

#### Scenario: Recovery cleared when the backend fails again

- **WHEN** a backend with `recovered_at` 1762905600123 turns from `healthy` to `unhealthy`
- **THEN** its `recovered_at` is `null`

##### Example: recovered_at after each transition

| Transition | `recovered_at` before | `checked_at` of the check | `recovered_at` after |
| --- | --- | --- | --- |
| unhealthy → healthy | null | 1762905600123 | 1762905600123 |
| unknown → healthy | null | 1762905600123 | null |
| healthy → unhealthy | 1762905600123 | 1762905609000 | null |
| none (healthy stays healthy) | 1762905600123 | 1762905602000 | 1762905600123 |

<!-- @trace
source: emfor-slow-start
updated: 2026-11-14
code:
  - examples/emfor.toml
  - crates/emfor-daemon/src/state.rs
  - tools/emfor-fixture/src/lib.rs
  - docs/manual.zh_TW/07-dns.md
  - tests/conformance/v1/README.md
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-format/src/rules.rs
  - tests/conformance/v1/cases.json
  - crates/emfor-format/src/lib.rs
  - docs/manual/10-dns.md
  - crates/emfor-daemon/src/select.rs
  - crates/emfor-daemon/src/writer.rs
  - docs/manual/05-configuring.md
  - crates/emfor-daemon/src/supervisor.rs
  - docs/manual.zh_TW/05-backend-selection.md
  - crates/emfor-daemon/src/metrics.rs
  - CHANGELOG.md
  - docs/manual/08-choosing-a-backend.md
  - clients/rust/src/select.rs
  - crates/emfor-daemon/src/live.rs
  - crates/emfor-daemon/src/dns.rs
  - docs/manual.zh_TW/03-configuration.md
  - clients/rust/src/client.rs
-->

---
### Requirement: Store record format version 2

The store SHALL contain these keys: `meta/schema_version` with value `2`; `meta/heartbeat` with the current Unix time in milliseconds as a decimal string; `meta/started_at` with the daemon start time in Unix milliseconds; `meta/site` with the config's top-level `site` label, present only when the config sets `site`; and one `svc/<service name>` key per configured service. Each service value SHALL be a JSON object with `name` (string), `on_all_down` (`"open"` or `"closed"`), `balance` (`"round-robin"`, `"sticky"`, `"failover"`, `"weighted"`, `"locality"`, or `"fastest"`), `all_down` (boolean), `slow_start_ms` (the service's `slow_start` in milliseconds as a non-negative integer, 0 when slow start is off), `backends` (array in config order), and, only when `balance` is `"fastest"`, `pool` (array of backend `id` strings in config order, empty when no backend is fast, as defined by the backend-selection requirement "Fast membership decided by the daemon"). Each backend object SHALL have `id` (backend string from config), `ip` (string), `port` (number), `weight` (number from 1 to 100), `site` (string, or `null` when the backend has no site), `backup` (boolean, `true` for a backend configured with `backup = true`), `state` (`"unknown"`, `"healthy"`, or `"unhealthy"`), `checked_at` (Unix milliseconds when the last check finished, or `null` before the first check), `reason` (message of the last `down` or `error` result, or `null` after an `up`), `latency_us` (the backend's check latency in microseconds as a non-negative integer, or `null` when it has none; see "Check latency"), and `recovered_at` (Unix milliseconds of the check that last turned the backend from `unhealthy` to `healthy`, or `null`; see "Recovery time in the store"). Readers SHALL ignore object fields and keys they do not know, and SHALL read a missing `weight` as 1, a missing `site` as `null`, a missing `latency_us` as `null`, a missing `pool` as empty, a missing `slow_start_ms` as 0, a missing `recovered_at` as `null`, and a missing `backup` as `false`. A value a reader does not know SHALL NOT make the record unreadable: a backend `state` it does not know SHALL count as `unhealthy` (never healthy, and not preferred like `unknown`), and an `on_all_down` it does not know as `open`; for `balance` see the client-lookup requirement "Unknown balance falls back to round-robin". A later format that adds a `state` or `on_all_down` value which older readers must not treat this way SHALL raise `meta/schema_version`. Version 2 differs from version 1 only by the `backup` field; a reader that accepts version 2 SHALL also accept a store whose `meta/schema_version` is `1` and read it the same way. A reload that sets, changes or removes the top-level `site` SHALL write or delete `meta/site` accordingly.

#### Scenario: Service record after checks

- **WHEN** service `api.svc.emfor` has backend `10.0.0.11:8080` healthy and `10.0.0.12:8080` unhealthy after a refused connection
- **THEN** key `svc/api.svc.emfor` holds a JSON object with `all_down` false and two backends in config order, the second having `state` `"unhealthy"` and a non-null `reason`

#### Scenario: Balance written from config

- **WHEN** service `api.svc.emfor` sets `balance = "failover"` and the daemon starts
- **THEN** key `svc/api.svc.emfor` holds a JSON object whose `balance` is `"failover"`

#### Scenario: Host site written and removed

- **WHEN** the daemon starts with top-level `site = "dc1"`, then the config is reloaded without `site`
- **THEN** key `meta/site` holds `dc1` after the start and does not exist after the reload

#### Scenario: Values from a newer daemon

- **WHEN** a reader gets a service record whose `on_all_down` is `"some-future-mode"` and one of whose backends has `state` `"some-future-state"`
- **THEN** the record is read, the service acts as `open` and that backend as `unhealthy`; `emfor status` shows them as `on_all_down=unknown` and `unrecognized`

##### Example: record shape

- **GIVEN** service `db.svc.emfor` with `on_all_down = "closed"`, no `balance` setting, and one backend `[2001:db8::5]:5432` given as a string, that has passed `rise` checks, last check finished at 1762905600123
- **WHEN** a reader gets key `svc/db.svc.emfor`
- **THEN** the value parses to `{"name":"db.svc.emfor","on_all_down":"closed","balance":"round-robin","all_down":false,"slow_start_ms":0,"backends":[{"id":"[2001:db8::5]:5432","ip":"2001:db8::5","port":5432,"weight":1,"site":null,"backup":false,"state":"healthy","checked_at":1762905600123,"reason":null,"latency_us":1834,"recovered_at":null}]}` when its smoothed check latency is 1834 microseconds

##### Example: weight and site written

- **GIVEN** service `api.svc.emfor` with backend `{ addr = "10.0.0.11:8080", weight = 3, site = "dc1" }`
- **WHEN** a reader gets key `svc/api.svc.emfor`
- **THEN** that backend object has `"weight":3` and `"site":"dc1"`

##### Example: backup written

- **GIVEN** service `api.svc.emfor` with backends `10.0.0.11:8080` and `{ addr = "10.0.1.11:8080", backup = true }`
- **WHEN** a reader gets key `svc/api.svc.emfor` and `meta/schema_version`
- **THEN** the first backend object has `"backup":false`, the second has `"backup":true`, and `meta/schema_version` is `2`

##### Example: slow start fields written

- **GIVEN** service `api.svc.emfor` with `slow_start = "30s"` whose backend `10.0.0.11:8080` turned from `unhealthy` to `healthy` after a check that finished at 1762905600123
- **WHEN** a reader gets key `svc/api.svc.emfor`
- **THEN** the service object has `"slow_start_ms":30000` and that backend object has `"recovered_at":1762905600123`

<!-- @trace
source: emfor-backup-backends
updated: 2026-11-14
code:
  - docs/manual.zh_TW/05-backend-selection.md
  - clients/go/emfor.go
  - crates/emfor-daemon/src/status.rs
  - tests/conformance/v1/README.md
  - clients/python/emfor/__init__.py
  - crates/emfor-daemon/src/writer.rs
  - docs/manual.zh_TW/07-dns.md
  - examples/emfor.toml
  - tests/conformance/v1/cases.json
  - README.md
  - clients/rust/src/lib.rs
  - clients/perl/README.md
  - clients/rust/src/client.rs
  - crates/emfor-format/src/lib.rs
  - docs/manual.zh_TW/03-configuration.md
  - crates/emfor-daemon/src/state.rs
  - clients/c/README.md
  - crates/emfor-daemon/src/select.rs
  - crates/emfor-daemon/src/config.rs
  - clients/python/README.md
  - clients/rust/README.md
  - docs/manual/09-clients.md
  - docs/manual/10-dns.md
  - CHANGELOG.md
  - docs/manual/05-configuring.md
  - crates/emfor-daemon/src/dns.rs
  - docs/manual.zh_TW/06-clients.md
  - docs/manual/08-choosing-a-backend.md
  - clients/rust/src/select.rs
  - crates/emfor-daemon/src/metrics.rs
  - crates/emfor-format/src/rules.rs
  - clients/go/README.md
  - clients/php/README.md
tests:
  - crates/emfor-daemon/tests/daemon.rs
  - clients/rust/tests/conformance_capi.rs
-->

---
### Requirement: Drained backend record

A backend record MAY have `drain` (boolean) and `checked_state` (`"unknown"`, `"healthy"` or `"unhealthy"`). A record of a backend with `drain = true` in the config SHALL be written with `drain` true, `state` `"unhealthy"`, `reason` `"drained"` and `checked_state` set to the state the checks gave. A record of a backend without drain SHALL NOT contain `drain` or `checked_state`, so that a store without drained backends is unchanged. Readers SHALL read a missing `drain` as `false` and a missing `checked_state` as absent. The daemon SHALL keep the checked state and reason in memory while a backend is drained, and when `drain` is removed SHALL write them back at once. `all_down` SHALL NOT count a drained backend as healthy. `meta/schema_version` SHALL stay `2`, because an older reader reads a drained backend as an unhealthy one.

#### Scenario: Drained backend as stored

- **WHEN** a backend that is healthy has `drain = true` in the config
- **THEN** its record contains `"state":"unhealthy"`, `"reason":"drained"`, `"drain":true` and `"checked_state":"healthy"`

#### Scenario: Backend without drain is unchanged

- **WHEN** no backend of a service sets `drain`
- **THEN** no record of that service contains `drain` or `checked_state`

#### Scenario: All backends drained

- **WHEN** every backend of a service is drained
- **THEN** `all_down` is true

#### Scenario: Older reader

- **WHEN** a reader that does not know `drain` reads a drained backend
- **THEN** it reads an unhealthy backend and does not fail

---
### Requirement: Store file mode warning

When `[store] file_mode` or `[store] lock_file_mode` has the bit that lets other users write (`0002`), `emfor check-config` SHALL write one warning line for each such option to standard error, and the daemon SHALL log one line at `warn` level for each such option at start. Each line SHALL tell the reader, in one line, four things: which option it is and its mode; what that mode lets any local user do (for `lock_file_mode`: write the lock file, which holds LMDB's reader table and the lock the daemon takes for every commit, so that any local user can stop the daemon's commits and make every client see a stale store; for `file_mode`: write the data file that the clients read, so that any local user can change what every lookup returns); what to set instead (the default of that option, `"0660"` for `lock_file_mode` and `"0640"` for `file_mode`, and that the users of the applications have to be in the group of the daemon); and where to read more (the section "Who can use the store" of the operations chapter of the manual). A line SHALL also say that the daemon sets the mode on the existing files at every start, so that the reader of `emfor check-config` knows that the value takes effect at the next start. This SHALL NOT be an error: the exit status of `emfor check-config` and the start of the daemon SHALL be the same as without the warning. The mode bit for other users to read SHALL NOT cause a warning. `[store]` settings are applied only at start, so a reload SHALL NOT repeat the warning.

#### Scenario: World-writable lock file

- **WHEN** the config has `lock_file_mode = "0666"` and an operator runs `emfor check-config`
- **THEN** standard error has one line that names `lock_file_mode` and `0666`, says that any local user can stop the daemon's commits, says to use `"0660"` with the application users in the group of the daemon, and names the section "Who can use the store"; standard output has `config ok: ...`, and the exit status is 0

#### Scenario: Daemon starts with a world-writable mode

- **WHEN** the daemon starts with `file_mode = "0666"`
- **THEN** it logs one `warn` line that names `file_mode` and `0666`, says that any local user can change the data file that the clients read, says to use `"0640"` with the application users in the group of the daemon, and names the section "Who can use the store"; the daemon runs

##### Example: which modes warn

| `file_mode` | `lock_file_mode` | Warning lines |
| --- | --- | --- |
| absent | absent | none |
| `"0640"` | `"0660"` | none |
| `"0644"` | `"0660"` | none |
| `"0644"` | `"0666"` | 1, for `lock_file_mode`, recommending `"0660"` |
| `"0666"` | `"0660"` | 1, for `file_mode`, recommending `"0640"` |
| `"0666"` | `"0666"` | 2, one for each option |
| `"0662"` | `"0640"` | 1, for `file_mode`, recommending `"0640"` |

<!-- @trace
source: emfor-store-mode-defaults
updated: 2026-11-21
code:
  - CHANGELOG.md
  - SECURITY.md
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-daemon/src/config.rs
  - crates/emfor-daemon/src/store.rs
  - docs/deploy/daemon.md
  - docs/manual.zh_TW/03-configuration.md
  - docs/manual.zh_TW/08-operations.md
  - docs/manual/05-configuring.md
  - docs/manual/12-operating.md
  - examples/emfor.toml
tests:
  - crates/emfor-daemon/tests/daemon.rs
-->

---
### Requirement: Silent checkers in the peer state

The key `meta/peers` SHALL hold, only while a member is silent, the field `silent_checkers`: an array of `{"service":<name>,"backend":<id>,"member":<member>}` for every silent checker (spec peer-group, "Silent assigned checkers"), ordered by service name, then backend id, then member. The daemon SHALL write the field only when the array is not empty, so that `meta/peers` is unchanged while no member is silent. A reader SHALL treat an absent field as an empty array.

#### Scenario: Silent member reaches the store

- **WHEN** a daemon in a peer group of three reports member `127.0.0.1:5304` silent for backend `127.0.0.1:8080` of `api.svc.emfor`
- **THEN** within 2 seconds `meta/peers` holds `"silent_checkers":[{"service":"api.svc.emfor","backend":"127.0.0.1:8080","member":"127.0.0.1:5304"}]`

#### Scenario: Field absent while nobody is silent

- **WHEN** no member is silent
- **THEN** `meta/peers` has no `silent_checkers` key

<!-- @trace
source: emfor-peer-silent-checker
updated: 2026-11-23
code:
  - CHANGELOG.md
  - crates/emfor-daemon/src/metrics.rs
  - crates/emfor-daemon/src/peers/stats.rs
  - crates/emfor-daemon/src/peers/task.rs
  - crates/emfor-daemon/src/quorum.rs
  - crates/emfor-daemon/src/schedule.rs
  - crates/emfor-daemon/src/status.rs
  - docs/manual.zh_TW/11-peer-groups.md
  - docs/manual.zh_TW/12-operating.md
  - docs/manual.zh_TW/16-troubleshooting.md
  - docs/manual/11-peer-groups.md
  - docs/manual/12-operating.md
  - docs/manual/16-troubleshooting.md
  - tools/peer-mismatch-test.sh
-->

---
### Requirement: Clock offsets in the peer state

The key `meta/peers` SHALL hold, only while a member is in the state "clock offset", the field `clock_offsets`: an array of `{"member":<member>,"offset_ms":<integer>}` for every such member (spec peer-group, "Clock offset of members"), ordered by member in byte order, where `offset_ms` is the member's timestamp minus this daemon's clock in milliseconds at the latest measurement, negative when the member's clock is behind. The daemon SHALL write the field only when the array is not empty, so that `meta/peers` is unchanged while no member is in the state. A reader SHALL treat an absent field as an empty array.

#### Scenario: Member behind reaches the store

- **WHEN** a daemon in a peer group of three has member `127.0.0.1:5304` in the state with a latest offset of -3000 milliseconds
- **THEN** within 2 seconds `meta/peers` holds `"clock_offsets":[{"member":"127.0.0.1:5304","offset_ms":-3000}]`

#### Scenario: Field absent while the clocks agree

- **WHEN** no member is in the state
- **THEN** `meta/peers` has no `clock_offsets` key

<!-- @trace
source: emfor-peer-clock-offset
updated: 2026-11-23
code:
  - CHANGELOG.md
  - crates/emfor-daemon/src/metrics.rs
  - crates/emfor-daemon/src/peers/group.rs
  - crates/emfor-daemon/src/peers/stats.rs
  - crates/emfor-daemon/src/peers/task.rs
  - crates/emfor-daemon/src/quorum.rs
  - crates/emfor-daemon/src/status.rs
  - docs/manual.zh_TW/11-peer-groups.md
  - docs/manual.zh_TW/12-operating.md
  - docs/manual.zh_TW/16-troubleshooting.md
  - docs/manual/11-peer-groups.md
  - docs/manual/12-operating.md
  - docs/manual/16-troubleshooting.md
  - tools/peer-clock-test.sh
-->

---
### Requirement: Clock jump log line

The daemon SHALL compare, at each heartbeat tick, the wall-clock time elapsed since the previous tick with the monotonic time elapsed since the previous tick. When the two differ by more than 2000 milliseconds, the daemon SHALL treat it as a host clock jump and write one `warn` log line with the fields `event` set to `clock_jumped`, `direction` set to `forward` when the wall clock advanced more than the monotonic clock and to `backward` otherwise, and `jump_ms` set to the absolute difference in milliseconds. The message SHALL say that the host clock jumped, in which direction and by how many seconds, and that slewing is preferred to stepping. The first tick after start SHALL only record the baseline and SHALL NOT be compared. The daemon SHALL write at most one `clock_jumped` line per 10 seconds; jumps inside that period SHALL still be counted by the clock jump counter. A tick that arrives late while both clocks advance equally SHALL NOT produce a line. The line SHALL NOT change the heartbeat value written, the store format or the readers' staleness decision.

#### Scenario: Wall clock stepped forward

- **WHEN** the previous tick saw wall time T and monotonic time M, and the next tick sees wall time T + 1000 + 7000 and monotonic time M + 1000
- **THEN** the daemon writes one `warn` line with `event = clock_jumped`, `direction = forward` and `jump_ms = 7000`

#### Scenario: Wall clock stepped backward

- **WHEN** between two ticks the wall clock moved back 4000 milliseconds while the monotonic clock advanced 1000 milliseconds
- **THEN** the daemon writes one `warn` line with `event = clock_jumped`, `direction = backward` and `jump_ms = 5000`

#### Scenario: Late tick without a clock change

- **WHEN** the writer is busy and the next tick arrives 6000 milliseconds after the previous one, and both the wall clock and the monotonic clock advanced 6000 milliseconds
- **THEN** no `clock_jumped` line is written

#### Scenario: Difference at the threshold

- **WHEN** the wall clock and the monotonic clock differ by exactly 2000 milliseconds between two ticks
- **THEN** no line is written, and with a difference of 2001 milliseconds one line is written

#### Scenario: First tick is only a baseline

- **WHEN** the daemon has just started and handles its first heartbeat tick
- **THEN** no comparison is made and no `clock_jumped` line is written, even if the host clock was stepped during start-up

#### Scenario: Repeated jumps are limited

- **WHEN** the clock jumps at tick 20 and again at tick 25 (5 seconds later)
- **THEN** one `clock_jumped` line is written for the first jump, none for the second, and the clock jump counter counts both

<!-- @trace
source: emfor-clock-jump-log
updated: 2026-11-25
code:
  - CHANGELOG.md
  - crates/emfor-daemon/src/clock_watch.rs
  - crates/emfor-daemon/src/lib.rs
  - crates/emfor-daemon/src/live.rs
  - crates/emfor-daemon/src/metrics.rs
  - crates/emfor-daemon/src/writer.rs
  - docs/manual.zh_TW/12-operating.md
  - docs/manual.zh_TW/16-troubleshooting.md
  - docs/manual/12-operating.md
  - docs/manual/16-troubleshooting.md
-->

---
### Requirement: Offline store check command

`emfor store-check` SHALL perform a read-only structural page check of an LMDB state store file, without taking the daemon's writer lock, modifying, creating or moving any file, starting the async runtime, or starting plugins. It SHALL walk the reachable pages with the same page rules as the daemon's check at start (see "Damaged store is replaced at start"), and SHALL be stricter than that check about the two meta pages, as stated below. This command SHALL NOT change which stores the daemon keeps, moves aside or refuses at start.

The target path SHALL be determined as follows:
- When `--path <PATH>` is given, `emfor store-check` SHALL check `<PATH>` without reading or validating the config file, even if `--config` points to a missing or invalid file.
- When `--path` is omitted, `emfor store-check` SHALL read only the `[store]` table from `--config` (or the build-time default config path when `--config` is absent) and check `[store] path` (or `/var/lib/emfor/state.mdb` when absent).

**Meta pages.** A meta page is valid when its page header has the meta page flag (`P_META`), its magic and data format version are those of the supported LMDB format, and the page size it records is a power of two from 512 to 65536. The command SHALL decide in this order:

1. When meta page 0 is valid, and meta page 1, read at the page size that page 0 records, is valid and records the same page size, both meta pages are valid.
2. Otherwise the command SHALL look for meta page 1 at every offset that is a power of two from 512 to 65536 and at which a whole page of that size is inside the file. A valid meta page that records a page size equal to its offset is meta page 1: the file SHALL be reported as damaged (status 1), naming meta page 0. This includes a meta page 0 that is valid in itself but records the wrong page size.
3. Otherwise, when meta page 0 is valid, a file shorter than two pages of the size it records SHALL be reported as truncated (status 1), and any other file as damaged (status 1), naming meta page 1.
4. Otherwise the file SHALL be reported as not recognized (status 2). This includes an empty file, a file too short to hold a meta page, a file that is not LMDB, zeroed meta pages, and a file whose two meta pages both have another format version or an unsupported page size.

A file with one valid meta page and one of another format version is therefore damaged (status 1): LMDB writes the same version to both.

With both meta pages valid, a file shorter than the newer one records SHALL be reported as truncated (status 1), and every page reachable from the newer one SHALL be checked. The end of the file reached while reading a page SHALL be damage (status 1); any other read error SHALL be a read error (status 2), never a passed check.

**Files that change.** One attempt SHALL open the path once, following symlinks, not blocking on a FIFO and refusing anything that is not a regular file; read only the file it opened; and then compare the device, inode, length and modification time that the opened file had before the read with those of the file now at the path. When they differ, or there is no file at the path any more, the file changed: the result of the attempt SHALL be discarded, and the command SHALL pause briefly and make a new attempt, which opens the path again. It SHALL make at most 3 such retries in one run; when the file changes in the attempt after the third, it SHALL report that the file changed during the check and exit 2. A failure to open the path SHALL end the check with status 2 without a retry.

The first attempt that saw no change SHALL decide the status, except when it found damage. Then the command SHALL wait approximately 200 ms and make a new attempt, because a running daemon commits before it extends the file to the recorded length. This second check SHALL NOT count as a retry, but SHALL be retried as above, from the same 3, when the file changes during it. Its result SHALL be final: damage gives status 1, a passed check status 0, and a file not recognized or a read error status 2.

**Results.** The command SHALL end with one of three statuses:
- Status `0` and a line on standard output naming the path and stating that the page check passed, and that this does not say that the daemon accepts the schema version or the values.
- Status `1` and a line on standard error naming the path and the damage found by the second check (such as a truncated store with both lengths, the bad meta page, or the tree and page number).
- Status `2` and a message on standard error when the command line is invalid, the config file cannot be read or is not a regular file, the target does not exist, is not a regular file or cannot be opened, a read error occurred, the file is not recognized, or it kept changing.

A closed standard output (such as `| head`) SHALL NOT change the status, as for `emfor status` and `emfor lookup`. Any other failure to write standard output SHALL be reported on standard error and exit 2.

#### Scenario: Intact store passes offline check

- **WHEN** an operator runs `emfor store-check --path /tmp/t/state.mdb` on an intact store file with both meta pages valid
- **THEN** the command prints a line containing `/tmp/t/state.mdb` to standard output noting that the page check passed, exits 0, and leaves `/tmp/t/state.mdb` and any sibling files unchanged

#### Scenario: Damaged or truncated store fails offline check

- **WHEN** an operator runs `emfor store-check --path /tmp/t/state.mdb.corrupt` on a truncated store (including a file shorter than two pages whose meta page 0 is valid) or a store with a damaged reachable page
- **THEN** the command prints the path and failure reason to standard error, exits 1, and does not move or delete `/tmp/t/state.mdb.corrupt`

#### Scenario: Single damaged meta page fails offline check

- **WHEN** only one of the two meta pages of a store is damaged: page 0 or page 1 is zeroed, has its meta page flag cleared, has another format version, or records another page size
- **THEN** `emfor store-check` prints the failing meta page to standard error and exits 1

##### Example: one bad meta page in a store with 4096-byte pages

| Damage | Reported | Exit status |
| --- | --- | --- |
| page 0 all zero | meta page 0 | 1 |
| page 0 page size set to 0 | meta page 0 | 1 |
| page 0 page size 8192 | meta page 0 | 1 |
| page 0 meta page flag cleared | meta page 0 | 1 |
| page 1 all zero | meta page 1 | 1 |
| page 1 meta page flag cleared | meta page 1 | 1 |
| page 1 format version 2 | meta page 1 | 1 |
| page 1 page size 8192 | meta page 1 | 1 |
| page 0 and page 1 all zero | not recognized | 2 |
| page 0 and page 1 format version 2 | not recognized | 2 |

#### Scenario: Start check keeps its own meta page rule

- **WHEN** one meta page of an existing store has another format version, the other is valid, and the daemon starts
- **THEN** the daemon's page check does not call the store damaged, the store file stays at its path, and the start fails with the error of LMDB, as before this command existed

#### Scenario: Empty, non-LMDB, or zeroed-meta store is not reported valid

- **WHEN** an operator runs `emfor store-check --path <file>` on an empty file, a file shorter than two pages whose meta page 0 is not valid, a non-LMDB file, or a store whose meta pages are both zeroed
- **THEN** the command prints a reason to standard error explaining that the file cannot be recognized as a supported LMDB store, exits 2, and leaves the file unchanged

#### Scenario: Symlink to valid store follows symlink

- **WHEN** `/tmp/t/link.mdb` is a symlink to an intact store file `/tmp/t/state.mdb` and an operator runs `emfor store-check --path /tmp/t/link.mdb`
- **THEN** the command checks `/tmp/t/state.mdb` and exits 0

#### Scenario: Missing, directory, FIFO, or unreadable target exits 2

- **WHEN** an operator runs `emfor store-check --path <target>` where `<target>` does not exist, is a directory, is a FIFO, or cannot be read
- **THEN** the command prints an error naming `<target>` to standard error, exits 2, does not block on a FIFO, and does not create any file

#### Scenario: Mid-read I/O error exits 2

- **WHEN** reading the store file fails with an error other than the end of the file after the file has been opened
- **THEN** `emfor store-check` prints the I/O error to standard error and exits 2 instead of exit 0

#### Scenario: Explicit path ignores invalid config

- **WHEN** an operator runs `emfor store-check --config /tmp/t/missing-or-bad.toml --path /tmp/t/state.mdb` on an intact store file
- **THEN** the command ignores the config file, checks `/tmp/t/state.mdb`, and exits 0

#### Scenario: Check beside a running daemon

- **WHEN** an emfor daemon is running with `/tmp/t/state.mdb` and an operator runs `emfor store-check --config <that config>`
- **THEN** the command reads only `[store]` from the config, does not take the writer lock, does not interrupt the daemon, and exits 0 once an attempt sees no change and finds no damage

#### Scenario: File replaced during the check

- **WHEN** another file is renamed over the path while an attempt reads the file it opened
- **THEN** the result of that attempt is discarded and the next attempt opens and checks the file now at the path

#### Scenario: Second check decides after damage

- **WHEN** an attempt that saw no change finds damage
- **THEN** the command checks the path again after about 200 ms, and the result of that check decides the status

##### Example: sequence of attempts

| Results of the attempts, in order | Exit status |
| --- | --- |
| passed | 0 |
| changed, passed | 0 |
| changed, changed, changed, passed | 0 |
| changed, changed, changed, changed | 2 |
| not recognized | 2 |
| read error | 2 |
| damaged, damaged | 1 |
| damaged, passed | 0 |
| damaged, not recognized | 2 |
| damaged, read error | 2 |
| damaged, changed, damaged | 1 |
| changed, changed, damaged, changed, passed | 0 |
| changed, changed, damaged, changed, changed | 2 |
| damaged, path cannot be opened | 2 |

#### Scenario: Closed stdout pipe preserves exit status

- **WHEN** `emfor store-check` checks an intact store and stdout is closed early (broken pipe, such as `| head`)
- **THEN** the command exits 0

#### Scenario: Full disk on standard output

- **WHEN** `emfor store-check` checks an intact store and writing standard output fails because the disk is full (Linux: standard output is `/dev/full`)
- **THEN** the command prints `cannot write the output` with the reason to standard error and exits 2

---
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

---
### Requirement: Negotiated peer format in meta/peers

Each member entry in `meta/peers` (`members[]`) SHALL include an optional `format` string (`"EMP1"`, `"EMP2"`, `"EMP3"`, or `"EMP4"`) reporting the datagram format last negotiated or accepted for that member, omitted when no message has been exchanged yet. It SHALL NOT include per-heartbeat timestamps (such as `last_seen_ms`) so steady-state heartbeats do not cause extra store commits. `meta/schema_version` SHALL remain unchanged.

#### Scenario: Format recorded without extra heartbeat writes

- **WHEN** member A exchanges encrypted `EMP3` heartbeats with member B
- **THEN** `meta/peers` shows `"format":"EMP3"` for B, and subsequent unchanged heartbeats do not trigger additional `meta/peers` writes

<!-- @trace
source: emfor-mtls-and-peer-signals
updated: 2026-12-25
code:
  - crates/emfor-daemon/src/peers/wire.rs
  - crates/emfor-daemon/src/cli.rs
  - crates/emfor-check/src/pgsql.rs
  - docs/manual/06-health-checks.md
  - docs/manual.zh_TW/06-health-checks.md
  - crates/emfor-check/src/grpc.rs
  - crates/emfor-check/src/ldap.rs
  - crates/emfor-check/src/mongodb.rs
  - docs/manual/13-security.md
  - crates/emfor-check/src/amqp.rs
  - crates/emfor-check/src/net.rs
  - crates/emfor-check/src/diameter.rs
  - crates/emfor-check/src/quic.rs
  - crates/emfor-check/src/options.rs
  - crates/emfor-daemon/src/peers/group.rs
  - docs/manual.zh_TW/07-plugins.md
  - crates/emfor-check/src/redis.rs
  - crates/emfor-daemon/src/quorum.rs
  - CHANGELOG.md
  - crates/emfor-check/src/smtp.rs
  - crates/emfor-daemon/src/checker/http.rs
  - crates/emfor-daemon/src/peers/task.rs
  - docs/manual/11-peer-groups.md
  - docs/manual.zh_TW/13-security.md
  - docs/manual/07-plugins.md
  - docs/manual.zh_TW/11-peer-groups.md
  - crates/emfor-check/src/sip.rs
  - crates/emfor-daemon/src/checker/tcp.rs
tests:
  - crates/emfor-daemon/tests/peers.rs
-->