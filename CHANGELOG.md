# Changelog

## Unreleased

### New

- **Mutual TLS (`tls_cert_file` / `tls_key_file`) across TLS-capable checks.**
  Previously only `diameter` accepted client certificates; `tcp` (with TLS),
  `http` (HTTPS), and the TLS-capable `emfor-check` plugins (`redis`, `ldap`,
  `pgsql`, `grpc`, `quic`, `sip`, `smtp`, `amqp`, `mongodb`) now accept the
  same paired options, with `http` rebuilding its cached client when either
  file changes.
- **Negotiated peer wire format in `meta/peers`.** Each entry in
  `meta/peers` `members[]` now includes an optional `"format"` (`"EMP1"`..`"EMP4"`)
  showing the last accepted format for that member, without adding per-heartbeat
  writes.
- **Graceful peer `leave` message.** On clean shutdown a daemon with `[peers]`
  sends one best-effort `leave` datagram to each member; receivers mark the
  sender not live immediately instead of waiting for the 3-second liveness
  window. Older peers treat `leave` as an unknown kind.
- **The daemon checks an existing store before it starts.** A data page of the
  store damaged in a way LMDB does not report ended the daemon with `SIGSEGV`
  or `SIGBUS` when it read or wrote it (a test on 2026-12-06, Linux arm64,
  release build: 71 of 216 starts). The daemon now reads the pages of the file
  and checks their structure. Then, before it starts any thread, a child
  process opens and reads the store and rewrites its keys on a copy of the
  file. When either step fails, or the child dies from a signal a damaged page
  causes or uses up its CPU time, the store is moved to `<path>.corrupt` as for
  damage LMDB reports, and the daemon starts with a new store. A child that is
  killed from outside or waits for a stalled disk is not a verdict: the store
  is kept and a warning says that it was not checked. The same test then ended
  none of 375 starts (and none of 423 on a store of another shape).
  - Only damage already in the file at start is covered. A page damaged while
    the daemon runs can still end it.
  - The copy is `<path>.verify` (with `<path>.verify-lock`), deleted after the
    check. It needs as much free space as the store; without it that part of
    the check is skipped.
  - The check adds about 30 ms to the start with 8000 backends (63 ms against
    34 ms), less with a smaller store. It holds the writer lock, so a store that
    another daemon is using is left alone. It has no setting.
  - `tools/docker-store-damage.sh` repeats the test, and
    `tools/store-damage-running.py` measures damage while the daemon runs.

- **`emfor store-check` checks a store file by hand.**
  `emfor store-check [--path <path>]` checks the page structure of a store, for
  example of a `state.mdb.corrupt`, without changing it and without the writer
  lock; without `--path` it takes `[store] path` from the config. It exits `0`
  when the page check passed, `1` when a second check about 200 ms later
  confirmed the damage, and `2` when the file is not an LMDB store, cannot be
  read or kept changing, or for a wrong option or config. It is stricter than
  the check at start: both meta pages must be valid. A passed check does not
  say that the daemon accepts the schema version or the values. Chapter 12 of
  the manual says what to do for each exit status.

### Fixes

- **A reload publishes the new check targets before it tells the check tasks.**
  With `[peers]`, a check that started in between could report its result to
  the peers with the digest of the old definition, or, for a new service, not
  send it at all. The targets are published first now, and a kept task that
  checks before its new `timeout` arrives keeps the digest of the definition it
  still runs. Found by reading the code; no run showed it.

- **With `[peers]`, a disagreement follows this daemon's own result.**
  `emfor_peer_disagreements` and the log line about a backend that is down at
  the peers but up here kept their old value until a new `down` vote arrived or
  the own check failed. Now an own `up` sets the disagreement and an own
  `error` clears it at once. A member with another definition of a service is
  also kept from counting as a silent checker for 60 seconds after the last
  mismatch; an older mismatch could still count until the next peer summary.

- **`/metrics`: a source the `allow` list refuses no longer uses the permits of
  the allowed ones.** The 16 connection permits were taken before the `allow`
  check, and a refused connection kept its permit while the 403 was written
  (up to 5 s), so 16 slow connections from a refused address could keep
  Prometheus out. Refused sources have 16 permits of their own now. Found by
  reading the code; no run showed it.

- **`lookup` and `status` read only a regular file as the config,** as `server`
  and `check-config` already did, instead of waiting on a FIFO. So a config
  from a pipe (`--config <(...)`) no longer works with them; write it to a file
  first. When the file cannot be opened they name the kind of error
  (`cannot read <path>: entity not found`), without the error number of the
  system.

- **Plugins.** An answer with a `reason` that is not a string ends the check
  with `invalid plugin response`; before, the whole line was logged and
  dropped, and the call waited for its timeout and counted towards a stall.
  Callers still waiting when a plugin is stopped are released.

- **Log lines are escaped in two more places.** For a plugin line that is not a
  response, the daemon escaped the quoted line but added the parser's error as
  it was; for an unknown `type` that error holds the whole value (up to the
  65536-byte line limit, with line feeds and text-direction controls), so a
  plugin could write log lines of its own. The error is now cut to 200
  characters and escaped as well. The values of a changed `[peers]` field are
  escaped too.

- **The C API and the wrappers.** `emfor_lookup` clears the message of
  `emfor_last_error()` when it succeeds, refuses `out_len` 0 before it looks
  anything up, and answers `EMFOR_INCOMPATIBLE` when the stored address holds a
  NUL byte (a C string would have ended at it). It also checks that the address
  fits before it advances the round-robin counter: a call with a buffer that is
  too small used to move it. The Python wrapper decodes the address as UTF-8
  (it was ASCII and raised on anything else).

- **Checks end their connections within a bound.** After the answer, `ldap`,
  `redis` and `smtp` wait at most 200 ms and `mysql` at most 1 s for the
  connection to close. Before, only the `timeout` of the check ended that wait,
  so a backend that had answered but stalled at the close was `down` with
  `timeout`; its answer counts now, if the check's `timeout` leaves room for
  the wait. A `quic` check that times out closes its connection and ends its
  control task.

- **A `grpc` check that times out ends its connection task.** The task that
  runs the HTTP/2 connection was ended only when the call finished; when the
  check's timeout dropped the call first, the task lived as long as the
  connection did. A backend that stops reading could keep it, and its file
  descriptor, after each timed-out check (found by reading the code; no run
  showed a leak).

- **Clearer results of some checks.** With `role = "replica"` and `max_lag`, a
  lag of NaN is `down` with `replication: lag unknown`; it counted as 0 seconds
  before. The `mysql` message for a lag that is not a number names the column
  the server sent; it always said `Seconds_Behind_Master`. A verified TLS check
  without `ca_file` on a host where no system CA certificate is usable ends in
  `error` with `tls: no usable system CA certificates found; set ca_file`;
  before, it went on with an empty trust store and blamed the backend.

- **Smaller fixes.** Registering with `kqueue` is tried again after `EINTR`; one
  background thread at a time writes the peer key record; the smoothed latency,
  the store size and the lengths read by the BER and RESP parsers cannot
  overflow; and explaining the tiers of a lookup takes time linear in the
  number of backends.

### Dependencies

- **`serde_json` 1.0.157 and `serde` 1.0.230.** 0.8.1 is built with
  `serde_json` 1.0.154, for which RustSec published RUSTSEC-2026-0649, 0650 and
  0659, and with `serde` 1.0.229, which was yanked from crates.io.

- **`sha2` 0.11.3 instead of 0.11.2.** 0.8.1 is built with `sha2` 0.11.2,
  which its authors yanked from crates.io on 2026-11-25 (0.11.3 is the fix; the
  changelog of `sha2` does not give a reason for the yank). The 0.11.3 fixes
  are for `aarch64` big-endian, an explicitly selected `aarch64-sha2` backend
  and 32-bit RISC-V, none of which emfor builds or selects. emfor uses SHA-256
  only. A comparison of 0.11.2 and 0.11.3 on arm64 (604 input lengths with the
  default and the soft backend, and 13 of them against `shasum`) found no
  difference; the x86-64 `avx2` SHA-512 backend, which 0.11.2 changed, was not
  run. Nothing to do for a 0.8.1 install.

- **Other updates:** `pin-project-lite` 0.2.19 (0.2.17, which 0.8.1 is built
  with, was yanked too), `rustls` 0.23.49, `rcgen` 0.14.12, `tokio-postgres`
  0.7.19, `postgres-protocol` 0.6.13, `postgres-types` 0.2.15, `rand` 0.10.5,
  `aws-lc-rs` 1.20.0 (with `aws-lc-sys` 0.48.0), `tokio` 1.54.2, `tracing`
  0.1.45, `tracing-subscriber` 0.3.24, `http` 1.6.0, and for the HTTP/3 part of
  the `quic` check `h3` 0.0.9 and `h3-quinn` 0.0.12.

### Documentation and tests

- **What a client does with a damaged store is stated correctly.** SECURITY.md
  and the threat model said that no store content can crash a client. That
  holds for damage LMDB reports and for a truncated file, which end in an error
  code. A data page damaged in a way LMDB does not report can end the
  application with `SIGBUS` (8 of 333 trials on 2026-12-06; none gave a wrong
  address). The clients did not change in this.

- **The manual says where to get the packages.** From 0.8.1 on, a GitHub
  Release carries the deb and rpm of emfor and `libemfor` for x86-64 and arm64
  with a `SHA256SUMS`. Chapters 2, 4 and 5 now say so, and chapter 4 shows how
  to check a download. The packages are not signed and not in an apt or dnf
  repository.

- **Smaller corrections.** docs/deploy/daemon.md suggests `[store] sync = true`
  for a host that can lose power (the default is unchanged). The threat model
  says that a peer `secret_file` with an unsafe mode or owner is refused; it
  read as if every credential file only gave a warning. New:
  docs/casa-assessment.md, an assessment of emfor against CASA, and
  docs/release-signing.md, the maintainer's notes on signing releases (both in
  Chinese; releases are not signed).

- **The plugin tests against real servers run every week.**
  `tests/plugins/run.sh` is a job of the Integrations workflow now. Before, it
  was run by hand when a change touched a plugin, and the last record of a run
  before 0.8.1 was from 2026-11-15. It passed on 2026-12-06 (13 plugins), on
  arm64 locally and on x86-64 in the workflow.

- **A seventh fuzz target, `store_pages`,** runs the page checks of the daemon
  and of `emfor store-check`. `tools/docker-fuzz.sh` now fails when a target
  fails, and no longer takes an empty `artifacts/` directory for a crash.

## 0.8.1 — 2026-11-30

**Breaking: none.**

**Upgrading.**

- Upgrade the daemon, `libemfor` and the client wrappers together, as for every
  release. The library is still `libemfor.so.0.8`. Apart from tests and the
  version number, nothing but the dependencies changed in the code of the
  daemon, `emfor-check`, `libemfor` and the clients: the config, the store and
  the other stable interfaces are those of 0.8.0.
- A copy you made of `examples/systemd/emfor.service` or of the scripts in
  `examples/deploy/` does not change by itself: copy the new one.

### Fixes

- **hickory 0.26.4 (GHSA-jwf5-j4q9-4jj8, severity low).** Before reading a DNS
  message, hickory up to 0.26.3 reserves room for as many questions as the
  header announces, without a limit: hickory-proto, which the advisory names,
  and in the same way hickory-server for the requests it receives. So the
  daemon's DNS server (`[dns]`) does it for requests over UDP and TCP (over UDP
  before its rate limit applies), and emfor-check's `dns` check for the answers
  of the backend it checks. 0.26.4 caps the room it reserves. 0.8.1 is built
  with it: `Cargo.lock` and the FreeBSD port's crate list take 0.26.4, and the
  crates require at least that version. 0.8.0 is built with 0.26.3; while you
  run it, use a firewall to limit who can reach a `[dns]` listener that is not
  on loopback.

- **`systemctl reload` no longer needs `/bin/kill`.** On a Debian system
  without the `procps` package the reload of the deb's unit failed
  (`status=203/EXEC`) and the daemon kept its old config. The units of the deb,
  the rpm and examples/systemd/emfor.service now send `SIGHUP` with the shell's
  `kill`. A copy of the example unit that you installed does not change by
  itself.

- **`emfor-drain.sh` reloads on FreeBSD and says when a reload fails.** Without
  `EMFOR_RELOAD`, examples/deploy/emfor-drain.sh now uses
  `service emfor reload` where there is no `systemctl`. Before, on FreeBSD it
  changed the file and then failed with `sh: systemctl: not found`. When the
  reload fails, the script now says that the file has the change and emfor may
  not have applied it, and exits with status 1 (before, with the status of the
  reload command). The file is not put back. Without arguments the script now
  prints the whole of its help text; the last lines were missing. Run on
  FreeBSD 15.1 (arm64) with emfor 0.8.0 and a renamed copy of the port's rc
  script: `on`, `off`, `wait-ready`, the old file put back after a refused
  `check-config`, and `check-config` as the daemon's user through `su -m`. The
  new default was run there with a stand-in `service` command.

- **`emfor-peers-sync.sh` tries a failed reload again.** After a reload that
  failed, the new list stayed in the file, and the next run found it unchanged
  and ended without a reload, so a timer reported one failure and emfor kept
  the old members until another reload or restart. The same happened after a
  run that was stopped while `check-config` ran. The script now makes
  `FILE.reload-pending` before it changes the file and removes it when a reload
  works (or when it puts the old file back), and a run that finds the list
  unchanged reloads again while it is there. Like `emfor-drain.sh`, it now uses
  `service emfor reload` where there is no `systemctl`. Run on FreeBSD 15.1
  (arm64) with emfor 0.8.0 and a renamed copy of the port's rc script: a new
  list applied by the reload, a failed reload tried again by the next run, a
  pending reload held back while `check-config` refuses the config, and the new
  default with a stand-in `service` command.

### Packages, recipes and documentation

- **The deb and rpm carry the third-party license notices.** The two programs
  contain many crates and the C code that some of them bundle (LMDB, AWS-LC),
  and their licenses ask for notices to come with a binary. Before, the
  packages held only emfor's own license. `tools/third-party-notices.py`, which
  `packages/build.sh` runs, writes `THIRD-PARTY` (every linked crate with its
  license, copyright and notice files) and `COPYRIGHT-rust-std.html` (the Rust
  standard library). The deb installs them in `/usr/share/doc/emfor/`, the rpm
  in `/usr/share/licenses/emfor/`. Making a package with `cargo deb` or
  `cargo generate-rpm` by hand now needs the script run first. With
  `--no-rust-std` the script writes `THIRD-PARTY` alone, for a package that
  leaves the standard library's notices to the toolchain's own package. The
  FreeBSD port in `packages/freebsd/` does so and installs the file in
  `share/emfor/` (the `COPYRIGHT-library.html` of the rust package there lists
  none of the standard library's dependencies).

- **Packages of the client library.** `packages/build.sh` also builds
  `libemfor` as a deb and an rpm for running (`libemfor0.8`, `libemfor`) and
  for building against (`libemfor-dev`, `libemfor-devel`), with their own
  license notices (`tools/third-party-notices.py --library`).
  `tools/libemfor-package-test.sh` tests them in Debian 11 and Rocky Linux 9
  containers; it passed on arm64 and x86-64. The builder image takes cargo-c
  and rpm now, and takes Debian's packages from the main archive only: the
  security updates of Debian 11, which is past its support, could no longer be
  fetched.

- **The deb has a test on a host, and the x86-64 packages a workflow.** New
  `tools/deb-host-test.sh` installs the deb on a Debian or Ubuntu machine with
  systemd (and purges it again: a test machine only) and checks install,
  reload, restart, a killed daemon, `dpkg -V`, removal, purge, and with the
  previous deb an upgrade and a downgrade. It passed on Ubuntu 24.04 arm64
  with 0.8.0, upgrading from 0.7.1. The new Packages workflow, started by hand,
  builds the packages on x86-64 and runs it, `tools/rpm-release-test.sh` and
  `tools/libemfor-package-test.sh` there (RELEASING.md). All passed on
  2026-11-30; the upgrades were between two builds that both carry 0.8.0-1.

- **A recipe for anycast with ExaBGP.** `examples/exabgp/emfor-exabgp.sh` runs
  under ExaBGP and announces an address with BGP only while an emfor service of
  the host is healthy (chapter 14, "Anycast with ExaBGP", with the settings
  ExaBGP needs and what was measured). `tests/exabgp/run.sh` tests it, also in
  the weekly Integrations workflow.

- **Manual.** Each client language has a page of its own, with the
  installation, a lookup and a connect program, the API and the common
  messages ([chapter 9](docs/manual/09-clients.md)). Chapter 12 says to check
  the group of the store files and what a `chgrp` did across restarts on
  FreeBSD and Linux. [docs/performance.md](docs/performance.md) has the CPU
  cost of health checks, measured on FreeBSD.

- **Other dependency updates:** `bytes` 1.12.2, `clap` 4.6.10, `h2` 0.4.21,
  `sha2` 0.11.2, `toml` 1.2.3 and `zeroize` 1.9.2, and through hickory-server
  `prefix-trie` 0.10.2 (was 0.8.4).

### Known limits

- Unchanged from 0.8.0, which kept those of 0.7.0, but for what they say about
  the packages: the deb and rpm have since been tested under systemd
  ([packages/README.md](packages/README.md)) and the FreeBSD port is in the
  ports tree. The deb and rpm are still not signed and not in an apt or dnf
  repository.
- The packages are built in a Debian 11 image. Debian 11 is past its support,
  and the image no longer fetches its security updates.

## 0.8.0 — 2026-11-25

**Breaking.** Interfaces that docs/compatibility.md lists as stable and that
change in this release:

- **Credential files must be regular files of bounded size.** A
  `password_file`, a RADIUS `secret_file`, a `tls_key_file`, a `tls_cert_file`
  or a `ca_file` that is a FIFO, a device or a directory, or larger than the
  limit (64 KiB; `tls_cert_file` and `tls_key_file` 1 MiB; `ca_file` 8 MiB),
  is refused now (a directory already failed with a read error; only its
  message changed). A link to a regular file still works. Details below.
- **A heartbeat far in the future counts as stale.** Clients stop taking the
  store for fresh when the host clock was set back by more than
  `EMFOR_MAX_STALENESS`. `emfor status` does the same with a fixed 3 s, and
  its exit status is 1 now where it was 0. A lookup in such a store sees
  every backend as unknown, in `emfor lookup` and in the client of every
  language: a `closed` service gives `ALL_DOWN` (exit status 1 of `emfor
  lookup`) where it gave an address, and an `open` service may give a backend
  that is unhealthy. Exit statuses and answers are stable interfaces. Details
  below.
- **`heartbeat_age_ms` can be negative.** In `emfor status --json` and in
  `emfor lookup --explain --json` (`store.heartbeat_age_ms`), when the
  heartbeat is later than the clock of the reader. A parser that expects a
  number of at least 0 has to accept a negative one.
- **Rust API:** `Explanation.heartbeat_age_ms` in `emfor-client` is an `i64`
  now (it was a `u64`).

**Upgrading.**

- `libemfor` is `libemfor.so.0.8` now (it was `libemfor.so.0.7`). A program
  linked against the C library has to be built again, and the Python, Perl,
  PHP and Go clients of this release load the new name. Install the new
  library next to the old one and move the programs one by one; the old file
  stays until the last one is moved.
- Upgrade every member of a peer group before setting `[peers] cipher =
  "aes-256-gcm"`: an earlier version counts `EMP4` as `malformed`.
- A config that uses a key added here (`[log] format`, `[peers] cipher`,
  `[metrics] allow`, an `http` check's `ca_file`) fails `emfor check-config`
  on an earlier version, so take it out before a downgrade.
- A reload now writes up to 51 lines about what it changed (50 and one for
  the rest), and every start
  and reload logs the SHA-256 of each config file it reads.
- After the upgrade, `emfor status` and `/metrics` have new lines and series
  (clock offsets and silent checkers of peer members, `emfor_clock_jumps_total`).
- **Coming from 0.6 or earlier: check the permissions of the store files.**
  Since 0.7.0 `[store] file_mode` and `lock_file_mode` default to `0640` and
  `0660` (they were `0644` and `0666`), and the daemon sets these modes on
  existing files at every start. An application whose user is not in the group
  of the store files gets `UNAVAILABLE` (`Permission denied`). The daemon sets
  the mode and not the group, so look at the group first (`ls -l` on the store
  and its `-lock` file): files that an earlier install left can have another
  group than the daemon's. On a FreeBSD 15.1 VM they were `wheel` while the
  daemon ran as `emfor`, so adding users to `emfor` alone was not enough
  there. Give the two files the daemon's group (`chgrp emfor`), add the
  application users to it (`usermod -aG emfor <user>`, on FreeBSD
  `pw groupmod emfor -m <user>`) and restart the applications; or set
  `file_mode = "0644"` and `lock_file_mode = "0666"` in `[store]` to keep the
  old behaviour, which lets every local user write the lock file. Tried on
  that VM with a temporary user in the group `emfor`: with the files in
  `wheel`, `emfor lookup` answered `UNAVAILABLE` (exit status 3); after
  `chgrp emfor` on the two files it gave an address (exit status 0). Not tried
  on Linux, nor across a restart of the daemon. More under 0.7.0.

- **Three small fixes around the clock of peer members and the log, and a
  threat-model note.** None of them is a stable interface.
  - A clock offset state that ends because no measurement of the member
    arrived for 10 s now logs `no clock offset of peer … measured for 10 s;
    the clock offset state is cleared` (`info`). It used to say `within limits
    again`, which is kept for a member that is back below the limit.
  - `emfor status` shows `clock of this host differs from every member` only
    when every member is off in the same direction (all ahead or all
    behind). With members on both sides of this host, it lists the members one
    by one.
  - With `[log] format = "json"`, the `config file read` lines of a start are
    JSON, like those of a reload. Lines before the format is known (plugin
    start, config errors, warnings about the config files) stay text.
  - docs/threat-model.md says what the clock measurement does not cover: a
    recorded datagram sent again with the source address of a member from
    which nothing was accepted yet can make that member look off in
    monitoring. Votes are not affected.

- **The daemon logs a jump of the host clock.** At each heartbeat (once a
  second) it compares how far the wall clock moved with how far a monotonic
  clock moved; when they differ by more than 2 seconds it writes a `warn`
  line with `event=clock_jumped`, `direction` (`forward` or `backward`) and
  `jump_ms`, and `emfor_clock_jumps_total` counts it. A busy or late tick
  moves both clocks alike and is not reported. At most one line is written
  every 10 seconds; every jump is still counted. The fields of this line are
  not stable. Nothing else changed: the heartbeat, the store and the client's
  staleness decision are the same. Chapters 12 and 16 (en and zh_TW) say how
  to alert on it. Measured on FreeBSD 15.1 (arm64 VM): 6 busy `yes` loops and
  a looping `dd` for 11 minutes (about 675 ticks) gave a largest difference
  of 1 ms and no line; setting the clock +30 s, -45 s (3 s later) and +15 s
  (12 s later) gave three counts and two lines (forward 29.7 s, forward
  15.0 s), the -45 s step being counted but not logged inside the 10 s
  period. A second run stepped the clock +30 s, then -45 s 12 s later, then
  +15 s 3 s after that: two lines (forward 29.1 s, backward 45.0 s) and three
  counts. The same load for 10 minutes in a Debian container on Linux 7.2 (arm64,
  597 ticks) also gave a largest difference of 1 ms and no line; the clock
  was not stepped there, because a container shares the host's clock. Not
  measured: x86-64, a host that suspends and resumes. The 2-second threshold
  and the 10-second period are choices, not tuned values.

- **A threat model page.** New `docs/threat-model.md` says what emfor
  protects, which boundaries an attacker can reach (backends, plugins, DNS,
  `/metrics`, the peer UDP port, local users), where each defense is and which
  gaps are open; `SECURITY.md` links to it. It comes from reading the code,
  not from a penetration test. It records that the peers check the sender
  against the UDP source address only, and what that allows: one member that
  holds the secret cannot turn a backend down (2 of its 3 assigned checkers
  must say down), two colluding members can. Nothing in the code changed.

- **The manual says how to read emfor with Vector.** Chapter 14 (en and
  zh_TW) has a Vector section: the `prometheus_scrape` source for `/metrics`,
  and the JSON log through a `remap` with `parse_json!`, from a file, from
  the journal (`journald` needs a `data_dir`) or, on FreeBSD, through a `sed`
  that cuts the syslog prefix into the `stdin` source. New
  `examples/vector/` has the three configs, and `tests/vector/run.sh` and
  `tests/vector/journald.sh` (docker, by hand, not by the CI) ran them with
  Vector 0.62.0. Vector itself was not run on FreeBSD: the 15.1 arm64
  package repository has no Vector package. Nothing in emfor changed.

- **The manual says how to keep emfor on some CPU cores.** Chapter 12 (en and
  zh_TW): `CPUAffinity=` in a drop-in, tried on Rocky Linux 9.9 (the daemon and
  its `exec` checks follow it). `docs/performance.md` reports that pinning
  threads with `taskset` did not raise lookup speed. No change to the program.

- **The manual says what was run for ping and SCTP checks.** Chapter 6 (en and
  zh_TW), "Ping and SCTP": the `exec` recipes were run under the packaged unit
  on Rocky Linux 9.9 and Ubuntu 24.04 (arm64, virtual machines). On Ubuntu the
  `ping` check failed for every backend until `net.ipv4.ping_group_range`
  included the `emfor` group (`runuser -u emfor -- ping` works there and is no
  proof); Rocky allows every group. SCTP through a Python script worked on both,
  after installing `kernel-modules-extra` and lifting the module blacklist on
  Rocky. Use a check `timeout` longer than `ping -W`. We still do not plan a
  built-in ICMP or SCTP check. Not tried on x86-64 or with IPv6.

- **`examples/snmp/emfor-snmp-trap.sh` sent nothing when a service went all
  down.** `emfor status --json` exits 1 then (and when the daemon is stale or
  stopped) but still prints the history; the script treated every non-zero
  exit as a failure and stopped, so the trap for the last backend going down
  came only after something recovered. It now stops only on exit 2 or no
  output. Chapter 14 (en and zh_TW) now says the script and the `snmpd extend`
  line were run against `snmptrapd` and `snmpd` 5.9.3 in a Debian 12
  container, that every backend sends an `unknown` to `healthy` trap after a
  daemon restart, and that `snmpd` caches the output for 5 seconds. New
  `tools/snmp-test.sh` repeats the run (docker, by hand, not by the CI).

- **The manual says what happens under SELinux enforcing.** Chapters 4, 13
  and 16 (en and zh_TW): the rpm was run on Rocky Linux 9.9 (aarch64, a
  virtual machine, `targeted` policy, enforcing). The daemon ran as
  `unconfined_service_t` and, with `tcp`, `http` and `exec` checks, DNS,
  `/metrics`, an encrypted peer group, the store and a reload, raised no AVC
  denial. We do not ship a policy module: a module that confines the daemon is
  extra hardening, not a need. The deb was run the same way on Ubuntu 24.04
  (arm64, a virtual machine, AppArmor enabled): no profile applies to the
  daemon and the kernel log has no `apparmor="DENIED"` line. x86-64 is still
  untested.

- **The manual says what `EMP3` and `EMP4` cost.** Chapter 11 (en and zh_TW),
  "Choosing AES-GCM": on one arm64 machine a datagram of 150 to 500 bytes took
  0.7 to 1.5 microseconds to seal or open in `EMP3` and 0.8 to 1.0 in `EMP4`
  (`EMP4` derives a key per datagram: slightly slower for a heartbeat, about
  30 % faster for 490 bytes). New `tools/bench-peer-crypto.sh` repeats it;
  not run on x86-64. Nothing in the daemon changed.

- **The manual says when two name servers make HAProxy answer 503.** Chapter
  14 (en and zh_TW), row "Name servers": with two name servers that disagree
  and several backends on one IP (one host, several ports), HAProxy 3.4.8
  answered a few requests with 503 (a slot with port 0). Six runs of 400
  requests each all had some (1 to 21 per run); six runs with a separate IP
  per backend had none. HAProxy 2.8 with the same setup (three runs) and
  HAProxy 3.4.8 with one name server (three runs) had none while the
  backends stayed up. With one backend stopped and started every 1.5 s, one
  name server was not enough when the backends share an IP: 7 runs of 100
  requests had 0 to 12 requests of 503 after about 3 s each (6 runs had
  some); with a separate IP per backend, 3 runs had 1 failed request each.
  On FreeBSD 15.1 (HAProxy 3.4.4) the same test gave 14 to 38 requests of
  503 per 100 with a shared IP and 1 to 2 with a separate IP per backend (4
  runs each): the 503 that 0.6.0 listed as unexplained there is this case.
  The 503s were not checked for port 0 directly. Nothing in emfor changed;
  the advice to use one name server stays, with a separate IP per backend.

- **Credential files must be regular files of bounded size.** `emfor-check`
  and the TLS options of the daemon read `password_file`, a RADIUS
  `secret_file`, `tls_key_file`, `tls_cert_file` and `ca_file` without
  waiting for a writer, and refuse a FIFO, a device or a directory (a link to
  a regular file is fine) and a file larger than 64 KiB (`tls_cert_file` and
  `tls_key_file`: 1 MiB; `ca_file`: 8 MiB). Before, a path pointed at a FIFO
  stopped the thread that read it. Compatibility: systemd `LoadCredential`,
  Docker secrets and Kubernetes secrets end up as regular files, so none of
  them is affected as far as we know (not tried on each). A Debian
  `ca-certificates.crt` is 224019 bytes, far below the limit. The daemon's
  `[peers] secret_file` shares the same code; its checks and messages are
  unchanged. The mode of these files is still only a warning; their owner is not checked.

- **A peer secret rotation is logged with a stable line.** When the content of
  `[peers] secret_file` changes (no reload needed), the daemon logs one `info`
  line with `change=peers_secret_rotated` and `secret_file=<path>`; the message
  text is unchanged. It never holds the secret or a hash of it. Chapters 11 and
  12 (en and zh_TW) describe it.

- **How to scrape `/metrics` over TLS.** `/metrics` still has no TLS of its
  own. Chapter 12 (en and zh_TW) has a section "Metrics over TLS": `listen`
  stays on loopback, nginx in front terminates TLS and asks the scraper for a
  certificate, and Prometheus uses `tls_config`. Chapter 13 and
  `docs/deploy/daemon.md` point to it. `tools/metrics-proxy-test.sh` tries the
  recipe in a container with nginx and a throwaway CA; Prometheus, HAProxy and
  stunnel were not tried.

- **The repository has a Nix flake.** It builds `emfor` (the daemon and
  `emfor-check`) and `libemfor`, and its NixOS module `services.emfor` writes
  `emfor.toml` from Nix settings and runs the daemon under the hardened unit of
  the deb and rpm packages. Chapter 4 (en and zh_TW) has a Nix section. Built
  and tested in a container on aarch64 Linux; not started on a NixOS machine.

- **A peer member whose clock is off is now shown before its messages are
  dropped.** The daemon measures, from every message of a member that passes
  the checks up to `site` (also one dropped as `stale`), the member's
  timestamp minus its own clock. When the last three messages are all at
  least 2 seconds off in one direction, `emfor status` has a line `peers:
  clock of <member> is <n.n> s behind this host` (or `ahead of`; one line
  about this host when every member of a group of three or more differs),
  `emfor status --json` has `peers.clock_offsets`, and the log has a `warn`
  and later an `info`. New metric `emfor_peer_clock_offset_seconds{peer}`
  (seconds, negative when the member is behind) for every measured member. The
  5 second limit, the votes and the protocol are unchanged. Chapters 11, 12
  and 16 (en and zh_TW) say so; `tools/peer-clock-test.sh` checks it with
  three containers and libfaketime.

- **The manual says what to do with several data centres.** Chapter 11
  ("Several data centres", en and zh_TW): one peer group per data centre, each
  with its own `site`, members and secret; why members of two sites do not
  belong in one group (single datagrams, 3-second liveness, 5-second clock
  limit); how backends in another data centre are checked and preferred.
  New `tools/peer-wan-test.sh` (run by hand in docker) measured it: a delay of
  1.5 s ± 0.5 s or 30 % loss on the peer messages did not make members leave;
  50 % loss did, for 6 of 60 seconds.

- **The FreeBSD port is in the ports tree.** `net-mgmt/emfor` (0.7.1) is now
  part of the FreeBSD ports tree. Chapters 1 and 4 (en and zh_TW) say
  `pkg install emfor` or `make -C /usr/ports/net-mgmt/emfor install clean`, and
  call `packages/freebsd/` a copy of the port. RELEASING.md adds the step of
  sending each new version to the ports tree.

- **The manual says how big the store gets, from a measurement.** New
  `tools/scale-test.sh` (run by hand in docker, not by the CI) starts up to
  8,000 `tcp` backends in 80 services and reports the store size, memory, CPU
  and the time to switch. Chapter 12 ("Sizing the store") has the table and a
  rule: 6 KB per backend, `map_size` at least twice that; the default 64 MiB
  fits about 5,000 backends. Nothing in the daemon changed.

- **A peer member that sends no results is now shown.** When a member is an
  assigned checker of a backend, is live and does not leave the service out,
  but sends no fresh result for it (it lacks the service or the backend, its
  check keeps giving `error`, or its packets do not arrive), the other members
  now report it after 10 seconds or 6 intervals of the service, whichever is
  longer: a line `peers: no results from <member> for <service> (<n> backends)`
  in `emfor status`, `peers.silent_checkers` in `emfor status --json`, the
  metric `emfor_peer_silent_checkers`, and a `warn` and an `info` log line.
  Nothing changes in the votes or on the wire. Chapter 11 ("When members
  differ", "Silent checkers"), chapter 12 and chapter 16 say so, and
  `tools/peer-mismatch-test.sh` runs three members in docker to check it.

- **The rpm has a test under systemd, and RHEL 8 is stated as unsupported.**
  New `tools/rpm-release-test.sh` (run before a release, not by the CI) starts
  Rocky Linux 9 with systemd as PID 1 in docker and checks install, start,
  reload, stop, `rpm -V`, removal, reinstall, and with the previous rpm an
  upgrade and a downgrade. RELEASING.md says how to run it. The rpm and the
  deb do not run on RHEL 8 (glibc 2.28; the binary needs 2.30): the manual
  (chapter 4) and `packages/README.md` now say so, and list what was tested.

- **The log can be JSON, and the fields of a state change are stable.** New
  `[log] format = "json"` (default `"text"`) writes one JSON object per line
  once the daemon has started with it (the lines before that, such as plugin
  start lines, config errors and the warnings about the config files, are
  text), with the fields of the event at the top level and
  `timestamp`, `level`, `target` and `message`. A reload that changes `format`
  is rejected like any restart-only setting. The state change line gains
  `event=backend_state_changed` (also in text, at the end of the line), and
  `event`, `service`, `backend`, `from`, `to`, `reason` and the JSON
  `timestamp` and `level` are now stable. Chapter 14 says why emfor has no SNMP
  or hook, and has an example script (`examples/snmp/emfor-snmp-trap.sh`; the
  entry on what was run is above) and net-snmp `extend`; chapter 12 describes the
  `history` of `emfor status --json`. New crate `tracing-serde`.

- **Peer messages can use AES-256-GCM (`EMP4`).** New `[peers] cipher`
  (`"chacha20-poly1305"`, the default, changes nothing; `"aes-256-gcm"`
  sends `EMP4` to every member; it needs `encrypt = true` and is reloadable).
  The nonce is a counter that restarts with each daemon start, under a key
  derived per start. Every daemon reads `EMP4`; an earlier version counts it
  as `malformed`, so upgrade all members before setting `cipher`. The audit
  log gains `field=cipher`. Chapter 13 has a FIPS section that says
  emfor has no FIPS mode: this is a different cipher, not a validated
  module.

- **The manual shows how to check ping and SCTP with `exec`.** emfor has no
  ICMP or SCTP checker; chapter 6 gives a wrapper script for `ping` (with
  what the unit's sandbox and `net.ipv4.ping_group_range` mean for it) and
  describes what an SCTP check program needs. The entry above says what was
  run. No code change.

- **The manual says which releases get fixes.** Only the latest one, with no
  backports before 1.0, no support contract and no promised response time
  (chapter 15). No code change.

- **The manual says where emfor stands on SELinux and AppArmor.** emfor ships
  no policy; the entry above says what was run under SELinux enforcing and
  AppArmor. Chapter 13
  lists what the daemon reads, writes, listens on and starts, for anyone who
  writes a policy; chapter 16 has a short way to find a denial. No code
  change.

- **`emfor status` no longer calls an empty store a version problem.** A store
  the daemon never wrote to (it exited at start, for example because the DNS
  port was taken) gives `store is empty: the daemon has not written to it yet;
  if it should be running, check its log` instead of `store format version
  (missing)`. A store with a heartbeat or services but no version keeps the
  old message.

- **A reload logs what it changed.** After an accepted reload the log has one
  line per difference (services and backends added, removed or changed,
  `drain`, a changed check definition by digest only, peer group settings),
  at most 50 per reload and then one line for the rest, before `config
  reloaded`. A change of `site`, of `[dns]`, of `[log] level` or a whole
  `[peers]` table added or removed has no line. The daemon also logs the
  SHA-256 of every config file it reads, at start and at each reload, with or
  without `include_dir`. Field names (`change`, `service`, `backend`, ...) are
  stable; the wording is not. Check options and secrets are never logged. The
  log cannot say who changed the files: use auditd for that.

- **`[metrics] allow` limits who can read `/metrics`.** A list of networks
  (`"10.0.0.0/8"`, `"fd00::/8"`); a connection from any other source gets
  `403 Forbidden` and no metrics. Loopback is not exempt once `allow` is set.
  Without `allow` nothing changes, except a warning at start and after a
  reload when `listen` has a non-loopback address and `allow` is not set. A changed `allow` needs a
  restart.

- **`http` checks take a `ca_file`.** For a server whose certificate a private
  CA signed, set `ca_file` to the CA's PEM file instead of installing it
  system-wide or turning off `tls_verify`. Only that file is trusted, not the
  system's CA certificates, as with the other checks that have a `ca_file`.
  A replaced file takes effect at the next check without a reload.

- **The manual says how far peer clocks may differ.** A peer message whose
  timestamp is more than 5 seconds from the receiver's clock, in either
  direction, is dropped as `stale`; chapters 11 and 16 now say so. No code
  change.

- **A heartbeat far in the future counts as stale.** When the clock of the
  host is set back by more than `EMFOR_MAX_STALENESS` (3 s by default) and
  the daemon then stops writing, clients no longer take the store for fresh
  until the clock catches up; a lookup sees every backend as unknown, so
  `on_all_down` decides (`closed`: `ALL_DOWN`, exit status 1 of `emfor lookup`;
  `open`: every backend, healthy or not). `emfor status` applies the same rule with a
  fixed limit of 3 s (it does not read `EMFOR_MAX_STALENESS`) and exits with 1
  in that case, where it exited with 0 before. With a live daemon the
  clients see a stale store for up to about a second, until its next
  heartbeat. `emfor status` says `heartbeat <age> in the future`, and
  `heartbeat_age_ms` in `--json` is negative in that case.
- **`emfor lookup --explain` agrees** (without `--dns`; `--dns` explains the
  DNS server, which still takes a future heartbeat for fresh). For a heartbeat later than now it says
  `heartbeat <age> in the future` and, when that is stale, `the heartbeat is
  more than <max> ahead of the clock`, instead of an age of 0 that is
  "older than" the limit; `store.heartbeat_age_ms` in `--json` is negative.
  In the Rust crate `Explanation.heartbeat_age_ms` is now an `i64` (it was a
  `u64`).

## 0.7.1 — 2026-11-22

The daemon, the store format and the plugin protocol are unchanged: this is
about the packages, the documents and the examples.

- **The rpm ships the manual and the Prometheus rules**, as the deb does:
  `/usr/share/doc/emfor/manual/` and
  `/usr/share/doc/emfor/examples/prometheus/`.
- **A new user manual**, in English and Traditional Chinese
  ([docs/manual](docs/manual/README.md), `docs/manual.zh_TW`), in place of the
  earlier set of documents. Entries of this changelog that link to the old
  file names (`docs/manual/03-configuration.md` and the like) now point at
  files that are gone; the chapter numbers changed.
- **Managing emfor with Ansible, Puppet, Salt or Chef**: a section of
  [chapter 5](docs/manual/05-configuring.md) says where the usual defaults of
  such tools do not fit (reload, not restart; `check-config` as the daemon's
  user; the owner and mode rules), and the new
  [examples/deploy/emfor-check-staged.sh](examples/deploy/emfor-check-staged.sh)
  checks one `conf.d` file before it replaces the old one, for the validation
  option of the tool. Tried with Ansible 2.14, Puppet 7.23, Salt 3008 and Cinc
  Client 19.4 (the free build of Chef Infra Client).
- [docs/compatibility.md](docs/compatibility.md) lists `emfor lookup` among
  the stable interfaces: the address line without `--explain`, and `--json`.

### Known limits

Unchanged from 0.7.0.

## 0.7.0 — 2026-11-22

The store format (`meta/schema_version` 2) and the plugin protocol (1) are
unchanged: clients and plugins of 0.6.0 keep working with this daemon. The
shared library's name carries the minor version, so `libemfor` is now
`libemfor.so.0.7`: rebuild or reinstall what links against it
([docs/compatibility.md](docs/compatibility.md)).

**Read before you upgrade.** Several changes tighten defaults and can stop an
install that relied on the old behaviour; each has an entry below with the
fix:

- `exec` checks and plugins get a small environment: a check program that
  reads `HOME`, a proxy variable or the like needs `env_pass`.
- The store files are `0640` and `0660` by default: an application user that
  is not in the daemon's group gets `UNAVAILABLE` until it is added to it.
- A daemon that encrypts peer messages drops plaintext ones by default.
- A peer secret file must be owned by root or by the user running emfor.
- The main config file must not be writable by group or others, and must be
  owned by root or the user running emfor, as the fragments already had to
  be.
- `previous_secret_file` is used only for the secret the daemon replaced.


**`exec` checks and plugins no longer get the daemon's whole environment (hardening, breaking).**
A program that an `exec` check or a plugin starts used to inherit every
variable of the daemon's environment, so a secret set there (by a unit file,
for example) reached every check program. It now gets only `PATH`, `LANG`,
`TZ` and the `LC_*` variables, with the daemon's values, and `exec` also
gets `EMFOR_IP`, `EMFOR_PORT` and `EMFOR_SERVICE`. New: `env_pass`, a list of
variable names (never values), in `check_options` of an `exec` check and in
`[plugins."<name>"]`, adds variables the daemon has; a name the daemon does
not have is skipped. **Action on upgrade:** a check program or plugin that
reads `HOME`, a proxy variable, `LD_LIBRARY_PATH` or any other variable now
needs its name in `env_pass` (`emfor-check` also reads `SSL_CERT_FILE` and
`SSL_CERT_DIR`, to find the system CAs of a TLS check without `ca_file`); without it the program runs without that
variable, and `emfor check-config` does not warn about it. Changing a plugin's
`env_pass` restarts the plugin on reload, like changing its `command`, and
the names are part of the check definition that peers compare, so hosts of a
group must list the same names for a service.
Checked in a Debian container: fmt, clippy `-D warnings` and the full gate;
new tests for the environment of `exec` and of a plugin (also after a
restart), for the validation of `env_pass`, and for the restart on reload;
the tests of the environment fail when the clearing is taken out, and the
reload test fails when the comparison of `env_pass` is taken out; `tests/nagios/run.sh` passes. Not verified: on
macOS or FreeBSD, the `PATH` that systemd gives the daemon, and installs
whose check programs need variables that are not known here.

**Example scripts check what they hand on, and a flaky test is fixed (hardening).**
`examples/pf/emfor-pf-table.sh` now gives `pfctl` only addresses: an SRV
target that is not an IPv4 or IPv6 address in emfor's dashed form is skipped
with a line on stderr, `EMPTY` and the table name are checked at the start,
and the first line of a `pfctl` error is part of the script's own error.
`examples/nagios/check_emfor.sh` writes a `|` in a service name, backend id or
reason as `/` and a line feed as a space, so the text cannot end early and
start the perfdata; a quote in a perfdata label is doubled. The `fuzz.yml`
workflow takes its `seconds` input through an environment variable and
rejects anything that is not a number above 0 (0 would mean no time limit). The test
`removed_directory_is_a_failure` waits for the watch to report its failure
(up to 3 s) instead of sleeping a fixed time. Checked in a Debian container:
`tests/pf/validate.sh` (new; fails on the old script, which passed junk to
`pfctl`), `tests/nagios/run.sh` with a new case, fmt, clippy `-D warnings`
and the full gate. Not verified: a real FreeBSD with pf, a real Nagios, the
`fuzz.yml` change on GitHub Actions, and the race in the watch test, which was
not reproduced under CPU stress with either the old or the new test;
`tests/pf/validate.sh` is run by hand, not by the gate.

**An older peer result or heartbeat no longer overwrites a newer one (bug fix).**
The replay check lets a message that the network delivered late through, as
long as its `seq` is within 64 of the highest. The daemon then kept it as the
sender's latest result for the backend, or as the member's service tags,
replacing what a later message had set (and, for a result, making it look
fresh again). Each kept result and each member's tag list now remember the
`boot` and `seq` of the message they came from, and a message with the same
`boot` and a lower `seq` is counted as received but leaves them alone; one
with another `boot` (the sender restarted) replaces them. The wire format
and the replay window are unchanged. Checked in a Debian container: fmt,
clippy `-D warnings` and 1052 tests pass, 17 ignored; seven new tests, six of which fail when
the comparison is turned off (the seventh checks that stamps are dropped with
the member). Not verified: real network reordering between
hosts (the tests feed messages in the reordered sequence); the new tests were
not run against the old code as such, only with the comparison removed.

**A client that opens the store while the daemon pads it no longer fails (bug fix).**
The daemon commits a write and only then extends the data file to the length
LMDB records, so for a moment the file is shorter than recorded. A client
that opened the store in that gap refused it as truncated and kept that
failure for one second. It now measures the file again up to 5 times, 20 ms
apart (about 100 ms), and opens the store once it is long enough; a file that
stays short fails as before, with the same message, after those 100 ms (other
lookups of that client wait meanwhile). The switch to a replaced store does
not recheck, because it runs under the same lock every 100 ms. Only the Rust client opens the store;
the other languages use it through libemfor. Checked in a Debian container:
the gap measured with a temporary test (longest 11.9 µs, one run, Linux
only); two new tests, both of which fail with the rechecks set to 0, and a time limit added to the replaced-store test, which fails when that path rechecks; the
existing truncated-store tests are unchanged and pass. Not verified: macOS,
FreeBSD, a writer that is descheduled for long between commit and padding.

**`http` checks work on a host without system CA certificates (bug fix).**
On a host without CA certificates (a minimal install without
`ca-certificates`) every `http` check was an `error` with `cannot build http
client: builder error`, even with `scheme = "http"`, because building the
client read the system roots for a verifier that a plain request never uses.
With `scheme = "http"` the client is now built without certificate
verification (no TLS handshake happens on that scheme), so the check works.
`https` with verification on still needs the CA certificates, and its reason
now says so (`https checks need the system CA certificates unless tls_verify = false`). The deb and rpm packages
already depend on `ca-certificates`. Checked: the failure reproduced (one run) in a
Debian 13 container with its CA certificates removed (plain `http` and
verified `https` gave `builder error`), and after the change `http` is `up`
for 200 and `down` for 503 there, while with the old argument put back both
fail again; two unit tests (the reason text, and when verification is skipped); fmt, clippy `-D warnings` and the full
gate pass (1066 passed, 0 failed, 17 ignored). Not verified: macOS and
FreeBSD, other distributions.

**A hung config file no longer blocks a stop request, and a restarted plugin leaves no tasks behind (bug fixes).**
On `SIGHUP` the daemon read the config on the thread that runs its main
loop, so a config on a hung file system kept the daemon from handling
`SIGTERM` and from running its supervisor until the read returned; the read
now runs on a blocking thread and a stop request ends the reload (the stuck
thread is abandoned at exit, as before). When a plugin exited, stalled or was
stopped, the tasks that read its stdout and stderr and wrote to its stdin
lived on if a process outside the plugin's process group kept a pipe open;
they now end 100 ms after the plugin was reaped, after reading what was
left in the pipes, so the last stderr lines are still logged, also when the
plugin fails its handshake. Checked in a
Debian container: fmt, clippy `-D warnings` and 1045 tests pass, 17 ignored;
four new tests. Run against the old code, the stop-request test and the
restarted-plugin test fail (the latter also with the explicit abort taken
out); the other two were not run against it (one checks the single extra
reload, one that the last stderr lines survive, also for a failed handshake).
Not verified: a real hung NFS mount (a named pipe stands in for it);
FreeBSD and macOS; the task count uses tokio's live-task metric, not a count
of file descriptors.

**Plugin log text is escaped, the redis checker hides the AUTH password, the writer lock file is 0600 (bug fixes).**
A plugin's stderr lines and the name and version in its handshake reached the
log as sent, so a control character or a bidi override could forge a log line;
they now get the escaping that check reasons already had. A redis server that
echoed the AUTH password in its error put it into the check reason; the
password is now written as `***`. The `<store>.writer` lock file followed the
umask; it is now 0600, and an older file is set to 0600 at start (a failure
only warns). Checked in a Debian container: fmt, clippy `-D warnings` and
1041 tests pass, 17 ignored; five new unit tests. Not verified: a real redis that echoes
the password; a real package upgrade over an existing 0644 lock file; the
chmod failure path of the lock file; the plugin start line is tested through
its formatting function, not through a real handshake; the new tests were not
run against the old code.

**Three small fixes in the reading of `peers.secret_file` (bug fixes).**
A read of the old path that returned after a reload had changed `secret_file`
was applied as the current secret; it is now dropped, and the new path is
read. The kqueue watch (FreeBSD, macOS) opened the directory and the file
without `O_NONBLOCK`, so a path replaced by a FIFO could stop the watch thread
in `open`; it now opens them as `read_secret` does. `read_secret` read the whole
file into memory; it now reads at most 65537 bytes, and a `secret_file` or
`previous_secret_file` larger than 65536 bytes (the line feed included) is a
config error at that key (a compatibility change in name only: a secret
needs 32 bytes). Checked in a Debian container: fmt, clippy `-D warnings` and
1036 tests pass, 17 ignored; new tests for the dropped result of the old
path and for the size limit; on macOS `cargo check` and `cargo clippy -D
warnings` pass for the kqueue code. Not verified: the new tests were not run
against the old code; the kqueue open with a FIFO was not tried, on macOS or
FreeBSD, and the kqueue watch did not run on FreeBSD.

**`previous_secret_file` is used only for the secret the daemon replaced (compatibility change).**
A daemon that starts with `previous_secret_file` used it whenever it held a
secret other than the current one and `secret_file` had been modified less
than 120 seconds before. A retired secret could come back: after a later
change (K1 to K2) with `previous_secret_file` still holding K0, a restart within
120 seconds signed with K0 for 60 seconds and accepted it for 120, and the
members that had dropped K0 stopped hearing the host; `touch` or a restored
`secret_file` did the same. The daemon now keeps a record of the secrets it
has used in `<store path>-peers` (`state.mdb-peers` by default, mode 0600): a
SHA-256 fingerprint of the current secret and of the one it replaced, and when,
and never a secret. It is written at start (synchronously, once) and at each
change of the secret, on a thread of its own that the peer loop never waits for. At start `previous_secret_file` is used only when it
holds the secret the record says was replaced less than 120 seconds ago; a
change made while the daemon was stopped is dated by the modification time of
`secret_file`, as before. Otherwise it has no effect, with one `info` line that
says why. The first start of this version has no record, so it ignores
`previous_secret_file`, and a start in the middle of a secret change at that
moment behaves as when the option is not set; the next change is covered. A
record that cannot be written gives a warning, at most once a minute. Checked
in a Debian container: fmt, clippy `-D warnings` and the tests pass,
including new unit tests for the record (a round trip with mode 0600, no secret
in it, a garbled or missing file), for the decision (a secret replaced while
running, a change made while stopped, a secret retired earlier, a touched
file, no record) and for the write after a change of the running daemon, and
the restart test of the peer task changed to the new rule. Not verified: the new
tests were not run against the old code (it has no function to call; by
construction the old rule used K0 in the retired and touched cases), a real
rotation across several hosts, a record directory that is slow or full.

**The deploy scripts run `emfor check-config` as the daemon's user.**
`examples/deploy/emfor-peers-sync.sh` and `emfor-drain.sh` ran
`emfor check-config` as root, and check-config starts the plugins the config
declares, so a plugin ran as root outside the service's sandbox. They now run it
as `EMFOR_USER` (default `emfor`) with `runuser -u`, or `su -m` where there is
no `runuser`; they run it directly when not run as root or when the user is
`root`. The user must be able to read the config files and the secret file.
`status --json` and the reload are unchanged. Checked in a Debian container as
root: a declared plugin ran as uid 999 (the `emfor` user) through `runuser` and
through the `su -m` path (with `SHELL` set), and as uid 0 with
`EMFOR_USER=root`; without a plugin `emfor-peers-sync.sh` wrote the file and ran
the reload, and `emfor-drain.sh on` changed the line; a user that does not exist
makes check-config fail and the old file stay. Not verified: FreeBSD (`su -m`
there), `su -m` on Linux with the user's `nologin` shell and no `SHELL` (it fails
without a message; `runuser` is used first), the wait for the drained state of
`emfor-drain.sh on` (`jq` was not in the container), and the order of the
scripts (the new file is moved into place before check-config, as before).

**The main config file is checked like the fragments (compatibility change).**
`emfor server` (at start and at every reload) and `emfor check-config` now
refuse a main config file that group or others can write (mode `& 0o022`), or
that a user other than root and the user running emfor owns, with the same
error as for a file of `include_dir`, now followed by the command that fixes
it (`chmod g-w,o-w <path>` or `chown root <path>`; the fragments get the
same addition). The main file can declare a plugin `command`, which runs with
the daemon's rights, as a fragment can; only the fragments were checked. The
file is checked after it is opened and read from that open file; a link is
judged by the file it points to. `emfor status` and `emfor lookup` read only
`[store]` and do not check it, and the directory of the main file is not
checked. At start a refusal exits with status 2 before the store is opened; at
a reload the old config keeps running. The deb and rpm packages install the
file root-owned with mode `0644` (read from the 0.6.0 packages) and the FreeBSD
port copies a sample with `INSTALL_DATA`, so they are not affected; an
installation with a `0664` file, or one owned by another account, does not
start after the upgrade until `chmod g-w,o-w /etc/emfor/emfor.toml` (or `chown
root`) is run, which `emfor check-config` with the new binary reports first.
Checked with unit and integration tests in a Debian container (the mode table,
the owner, a link, the refusal at start and by `check-config`, the rejected
reload that then recovers, `status` and `lookup` with a `0664` file) and the
whole gate there: fmt, clippy `-D warnings` and 995 tests passed, 14 ignored,
also with `umask 002` (the tests write the main file with mode 0644 and no
longer depend on the umask); the four new refusal unit tests fail on the old
code. Not run on macOS or
FreeBSD by hand, and not tried on a real deb or rpm upgrade.

**The store files are only for the daemon's group by default (compatibility change).**
`[store] file_mode` and `lock_file_mode` now default to `"0640"` and `"0660"`
instead of `"0644"` and `"0666"`, so that only the daemon's user and its group
can read the store and write the lock file; the lock file holds LMDB's reader
table and the lock the daemon takes for every commit, and it was writable by
every local user. The daemon sets these modes on the existing files at every
start, so the first start of 0.7.0 changes the files that 0.6 left, and an
application whose user is not in the daemon's group (`emfor` in the deb and rpm
packages, which ship an `emfor.toml` without `[store]` keys and so take the
new defaults) gets `UNAVAILABLE` from the client. Before the upgrade, add the
application users to the group of the daemon (`usermod -aG emfor <user>`), or
write `file_mode = "0644"` and `lock_file_mode = "0666"` in `[store]` to keep
the old behaviour. `emfor check-config` and the daemon at start now warn, in
one line for each option, about a `file_mode` or `lock_file_mode` that other
users can write; the line says what the mode allows, what to set instead and
that the value takes effect at the next start. The warning is not an error and
is not repeated at a reload, because `[store]` is applied at start. Checked
with unit and integration tests in a Debian container (the defaults, the modes
set on existing files, the warning in `check-config` and at start). Not run on
macOS or FreeBSD by hand, and not tried on a real deb or rpm upgrade or with a
client in another group.

**Unencrypted peer messages are refused by default (compatibility change).**
`[peers] accept_plaintext` no longer defaults to `true`. Without a value it is
`false` while `encrypt` is `true` (the default since 0.4.0) and `true` while
`encrypt = false`. A daemon that encrypts now drops the plaintext (`EMP1`)
messages of a member that has `encrypt = false` or runs 0.3.0, counts them as
`plaintext` in `emfor_peer_messages_rejected_total`, and does not see that
member as live; it used to accept them and log a warning. A group in which
every member sends encrypted messages is not affected, and no config that was
valid becomes invalid: `encrypt = false` still accepts plaintext by default,
and `accept_plaintext = false` with `encrypt = false` is still an error.
To upgrade a group that still has members sending plaintext, give the hosts
that encrypt an explicit `accept_plaintext = true`: in the same config change
as the upgrade on a host that runs 0.3.0 or 0.4.0 (they do not know the key,
which was added in 0.5.0), or before the upgrade on one that runs 0.5.0 or
0.6.0. Once every member has `encrypt = true` and the `plaintext` counter stops
increasing, remove the line and reload. To keep the old behaviour, set
`accept_plaintext = true` and reload. Checked with the unit tests of the
default and the peer integration tests in a Debian container; four of the
existing peer tests (they sent `EMP1` to a daemon with the default, or relied
on it to take plaintext back after a reload) changed with it. Not run on macOS
or FreeBSD by hand, and not tried on a real group of 0.6 and 0.7 members.

**A peer secret that another account owns is refused (compatibility change).**
`secret_file` and `previous_secret_file` must now be owned by root or by the
user running emfor, as `include_dir` fragments already had to be: whoever owns
a file can rewrite it, whatever its mode says, and the secret authenticates and
encrypts every peer message. The group does not matter, and the modes
(0600 or 0640) are unchanged. A secret created by another account, for example
`alice` with mode 0640 and group `emfor`, is refused at start, by `emfor
check-config` and at reload, with an error at `peers.secret_file` that names
the owner's uid. To fix it, `chown root:emfor` (or `emfor:emfor`) the file on
every host before updating. `emfor check-config` compares the owner with the
user that runs it, so a secret owned by the emfor user is refused when another
account (not root) runs it; a secret owned by root is accepted for everyone.
A daemon that is running when the owner of the file changes keeps the last
valid secret and logs a warning, as it does for any secret file it can no
longer read. Checked with the unit tests in a Debian container (as root, so
the refusal of a file owned by another uid ran); not on macOS or FreeBSD by
hand.

**The systemd unit hides other processes and sets a umask.** The packaged unit
and `examples/systemd/emfor.service` now set `UMask=0027`, `ProtectProc=invisible`
and `ProcSubset=pid`, and carry a commented `#MemoryDenyWriteExecute=yes` for
setups whose plugins do not generate code at run time. The store files set their
own modes, so clients still read the store (the writer lock file is 0600).
`systemd-analyze security` rates the unit 1.5 (it was 1.7).
Checked with the deb in a Debian 12 (arm64) container running systemd 252: the
daemon, the `dns` plugin, `emfor lookup` as another user and `systemctl reload`
work, also with `MemoryDenyWriteExecute=yes`; not on Rocky Linux or FreeBSD.
A copy of the example unit has to be updated by hand.

**The peer secret is wiped from memory when it is dropped.** `Secret` in the
daemon zeroizes the secret and the keys derived from it (the `zeroize` crate,
already in the tree) when a value is dropped, for example after a reload that
changes the secret. A copy that was made elsewhere in memory is not tracked.

**The systemd unit stops retrying after five failed starts in a minute.**
With an invalid config (for example a `conf.d` file that group or others can
write), the config check in `ExecStartPre` fails with status 2, which
`RestartPreventExitStatus` does not see, so systemd retried every `RestartSec`
(2 seconds) until its default start limit stopped it, and with that limit and
`RestartSec=2s` it may never do: on systemd 252 (Rocky Linux 9) the unit was
retried 11 times in 22 seconds and was still retrying. The packaged unit
(`packages/common/emfor.service`, so the deb and the rpm) and
`examples/systemd/emfor.service` now set `StartLimitIntervalSec=60` and
`StartLimitBurst=5`: the unit is `failed` about nine seconds after the restart
and stays down until `systemctl reset-failed emfor` and `systemctl start emfor`.
The same limit stops a daemon that crashes five times in a minute. A copy of the
example unit has to be updated by hand; the packages bring the new one. Checked
with the rpm in a Rocky Linux 9.9 (arm64) container running systemd 252 as PID 1;
not on Debian or FreeBSD (which has no unit).

**The client's fork handlers no longer abort the process in a thread that is
exiting.** On FreeBSD `libemfor` registers `pthread_atfork` handlers that keep
the store lock in a thread-local while a `fork` is prepared. A `fork` from a
thread-local destructor, or a signal handler that forks in a thread whose
thread-locals are being destroyed, found that thread-local gone, and the
handler panicked; as it is an `extern "C"` function the panic cannot unwind, and
the process was aborted. The handlers now do nothing in that case (that `fork`
is not guarded, as before the handlers existed, but it returns). Found as an
occasional abort or hang of the test `fork_guard_signal` (about once in 800 runs
on Debian, and once in the CI of 0.6.0); that test now stops its signal thread
before it ends, and a new test, `fork_guard_tls_exit`, reproduces the case
every time. Checked on Debian (the stress run of 3600 passed, the new test
failed before the change and passes after) and in the CI on FreeBSD 14.5 and
15.1; not by hand on FreeBSD, and the hang, which was never caught while it
happened, is taken to have the same cause.

**Durations in the config are parsed by emfor itself.** The `humantime` crate,
which parsed `interval`, `timeout` and the other durations, is now flagged
unmaintained in the RustSec advisory database (RUSTSEC-2026-0542), and the new
`cargo deny` job in the CI failed on it. A small parser in
`crates/emfor-daemon/src/config.rs` replaces it and accepts the same syntax: one
or more number-and-unit terms such as `"500ms"`, `"1.5s"` or `"1h 30m"`, the
spelled-out units (`seconds`, `minutes`, ...) and `"0"`. The error message for
an invalid duration is the same. Checked on Debian: the tests of the old
parser's uses pass, and a new test lists forms that parse and forms that do not;
not compared against `humantime` on a large corpus, so a form that only it
accepted may be refused now.

**Warnings about secret files and clear-text passwords.** `emfor check-config`
(on standard error), the daemon at startup and on reload now warn when a
`password_file`, `secret_file` or `tls_key_file` in a service's `check_options`
can be read by every user or written by anyone but its owner, one line for each
file naming the services that use it, and when a `redis` or `ldap` check has a
`password_file` without `tls` (or `starttls` for ldap). Nothing is refused and
the exit status of `check-config` is the same; a config that works keeps
working. From the CASA self-assessment (docs/TODO.md 67). Checked on Debian with
unit tests of the warnings; the `check-config` and log output was not run
against a real redis or ldap plugin, and mysql, pgsql and mongodb are not
warned about (whether their password is sent in clear depends on the server).

**The peer secret file is checked on the file that was opened.** The peer
`secret_file` and `previous_secret_file` are now opened first and the opened file
is checked (mode, and that it is a regular file) and read, as the `include_dir`
fragments already were; before, the mode was checked on the name and the file
read from the name afterwards, so the file could be replaced in between, and a
FIFO named as the secret made the once-a-second re-read wait for a writer. A link
to a good file still works. The owner of the file is checked too, by the entry
above. From the CASA self-assessment (docs/TODO.md 67). Checked on
Debian with a unit test (a link works, a FIFO is refused without waiting); not on
macOS or FreeBSD by hand.

**Invisible format characters in a check's reason are escaped.** The reason of a
check result now has the invisible format characters that can hide or reorder
text (U+202E and the other bidirectional controls, the zero-width characters, the
soft hyphen, the tag characters) escaped as `\u{202e}`, as the control characters
already were, so a backend cannot make `emfor status` or a log show a service as
something else. Not the whole of Unicode category Cf, only that set, and no new
dependency. The "Reasons are bounded and printable" requirement of the
health-checking spec lists the characters (Spectra change
`emfor-reason-format-chars`). Checked on Debian with unit tests; not on macOS or
FreeBSD by hand.

**Peer members from a cloud API (manual chapter 8, both languages).**
`examples/deploy/emfor-peers-sync.sh` writes `[peers] members` into a `conf.d`
file from a list of addresses on its standard input, for a group whose hosts
come and go, and reloads emfor. It changes nothing for an unchanged list, an
empty answer, fewer than 2 or more than 64 addresses, or a line that is not an
address; it runs `emfor check-config` and puts the old file back if that
refuses. The chapter gives example commands for AWS and Google Cloud, and says
what a group sees while the hosts hold different lists. No change to the
daemon. Checked in a Debian container with three daemons on 127.0.0.1 to
127.0.0.3: a member added and removed by the script, unchanged and refused
inputs, and the rollback of a list that `check-config` refuses. Not run
against a real AWS or Google Cloud account, with systemd (`systemctl reload`)
or on FreeBSD.

**The rpm keeps a changed main config file on upgrade (bug fix).**
The rpm marked `/etc/emfor/emfor.toml` as `%config` and not `%config(noreplace)`
(`conf.d/README` already was). When the packaged file differs between two
versions, an upgrade then replaced a file the administrator had changed with
the packaged one, which holds only `include_dir`, and saved the changed one as
`emfor.toml.rpmsave`; the services, `[peers]` and `[store]` written in the main
file were gone, and the restart of the package script started the daemon
without them. The flag is now `noreplace`: an upgrade keeps the changed file
and writes the packaged one as `emfor.toml.rpmnew`. The packaged file is the
same in 0.6.0 and 0.7.0, so an upgrade from 0.6.0 does not meet the difference
in any case. Checked in a Rocky Linux 9 container with `rpm`: the flags of the
built package are `cn` for `emfor.toml` and `conf.d/README` (the 0.6.0 package
has `c` for `emfor.toml`); two test packages whose packaged `emfor.toml` has one
more line, built with each flag, upgraded from the 0.6.0 package after a local
edit: with `%config` the local file was replaced and `emfor.toml.rpmsave`
written, with `noreplace` the local file stayed and `emfor.toml.rpmnew` was
written (the scripts were not run: `--noscripts`, `--nodeps`). Not verified:
the real packaged scripts on an upgrade, a systemd start, other rpm versions
than the one of Rocky Linux 9, and the deb (dpkg asks about a changed
conffile and was not changed).

**The reason of a failed `http` check no longer holds the request URL (bug fix).**
The HTTP client appends the request URL to its error messages, so a `path` with
a token in its query string (`path = "/health?token=abc"`, which the validation
allows) ended up in the reason of a check that failed to connect or to
complete a TLS handshake, and the reason goes to the store, the log and
`emfor status`. The URL is now left out of the reasons the client's errors
produce; the backend address is in the service's configuration anyway. Checked in a Debian
container: fmt, clippy `-D warnings` and 1014 tests passed (17 ignored,
three of them benchmarks); three new tests (a refused connection, a failed
TLS handshake, a failed body read) check that the reason holds neither the
token nor the path, and the first two fail with the old code (the reason was
`error sending request for url (http://127.0.0.1:<port>/health?token=s3cret): ...`);
the body test also passes with the old code, because the client does not add
the URL to that error. Not checked: the other plugins of `emfor-check`
and the `http3` check, which the review did not point at and which were not
read for this; a TLS failure other than a clear-text answer to a handshake.

**`check-config` and the start-up log warn about more passwords sent without TLS (bug fix).**
The warning about a `password_file` without `tls` was given only for a check
named `redis` or `ldap`. It is now also given for `mysql`, `pgsql` and `amqp`
(when the plugin runs `emfor-check`), and the kind is read from the plugin's
command, so a plugin called `redis-check` that runs `emfor-check redis` is
warned about too. The reasons the review gave, read by the reviewer in the
drivers and not tried against real servers: `amqp` sends the password in
clear text with SASL PLAIN; with `SslMode::Disable` the `pgsql` driver sends it
in clear text to a server that asks, and a server that is not the real one
chooses what to ask; without TLS the `mysql` driver sends it encrypted with a
key that the server supplies. The old reason for leaving them out, that it
depends on the server's authentication method, does not hold because the one
who answers chooses the method. `mongodb` is still not warned about (SCRAM does
not send the password). It is a warning, never an error, and the defaults are
unchanged. A config with a `mysql`, `pgsql` or `amqp` check that has a
`password_file` and no `tls` now prints a line in `emfor check-config` and
in the start-up log. `docs/deploy/plugins.md` says so. `Config` now carries the
valid plugin declarations (`plugins`). Checked in a Debian container: fmt,
clippy `-D warnings` and 1017 tests passed (17 ignored, three of them
benchmarks); new unit tests for the five kinds with and without `tls`, a
renamed plugin, `mongodb`, and a plugin called `pgsql` that is not
`emfor-check`, while the existing `redis` and `ldap` tests pass unchanged. Not
verified: the new tests were not run against the old code (it could not
compile them; by construction it never warned for those kinds); no real
servers; the claims about the drivers.

**The peer secret file is watched, and a hung read no longer stops the peer loop (bug fix).**
The peer task read `[peers] secret_file` every second and waited for the
read, with no time limit, before it sent the heartbeats, checked which members
were live and handled received messages. With the file on a network file
system that does not answer, the read never returned, the whole loop stood
still, and the other members saw the host as not live after 3 seconds while
its checks and DNS went on. Two changes. First, the read is on a blocking
thread that the loop does not wait for: a read that does not finish within 200
milliseconds stays in flight, the loop goes on with the last valid secret, and
a new read starts only after the last one has finished, so a stuck read never
costs more than one thread; a read in flight for more than 5 seconds is warned
about, at most once a minute. Second, where the system allows it (inotify on
Linux, kqueue on FreeBSD and macOS) the directory of the file is watched, and
the file itself with kqueue, so that a write in place and a new file renamed
over it are seen when they happen and the file is read then, and not every
second (an event less than 100 milliseconds after the last read, or while a
read is running, is read by the next heartbeat instead, at most a second
later); it is also read every 30 seconds, for an event that was lost and for a
change made from another host to a file on a network file system. When the
watch cannot be set up or stops working, one `info` line says so and the file
is read every second as before; the watch is set up on a blocking thread too,
so a directory on a file system that does not answer does not stop the loop:
the file is read every heartbeat until the watch is ready. On a file system that answers, a new secret is
still applied before the next heartbeats. While a read hangs a secret change
is not seen, so a host whose file is stuck during a rotation signs and checks
with the old secret and its peers' new-secret messages are dropped as `auth`.
`nix` gets the features `inotify`, `event` and `poll`; no new crate. Checked in
a Debian container: fmt, clippy `-D warnings` and 1011 tests pass, 14 ignored
(twice in a row), including new ones for the reader (one read however many ticks pass, the warning after 5
seconds and not again within a minute, a slow read, a quick read, a read that
panics, a path changed during a read), for the watch with inotify (a write in
place, a rename over the file twice and then a write, a file created later, a
missing directory, a removed directory), for the source (a read on every tick
without a watch, a read on events and every 30 seconds with one, a changed
path, a watch that stops working) and for the loop (two hosts staying live
while a read hangs, a replaced file read at once with no read on the ticks),
and for the gap between event reads, an event during a running read, and a
watch that is slow to start. The watch tests (5) and the test of a watch that
stops working also passed on macOS (kqueue) once, after a fix: a removed
directory was not reported when the first events were only of the file. Not
verified: the kqueue watch on FreeBSD; no real hung
NFS mount; the 200 milliseconds, the 5 seconds and the 30 seconds are chosen,
not measured; the new tests were not run against the old code.

### Known limits

- The pf recipe (`tests/pf/run.sh`, with a real pf) and the Nagios examples
  (`tests/nagios/inside.sh`, and `check_tcp` and `check_http` of
  monitoring-plugins as `exec` checks) were run on FreeBSD 15.1-RELEASE
  (arm64, in a VM) after the changes of this release. Not tested: Nagios
  itself (only its plugins), 13.x, 14.x, poudriere, and amd64 beyond what the
  CI job covers.
- The container check that an `http` check works without system CA
  certificates was run once, on Debian 13, and is not part of the test gate.
- Everything in 0.6.0's known limits that is not listed here has not
  changed: the HAProxy 503 after a `server-template` slot with port 0 on
  FreeBSD, the deb and rpm tested in containers without systemd and not
  signed, the packages and the port not in any repository, no forward secrecy
  for peer messages, the `ldap` plugin against Active Directory only without
  a certificate, lookup throughput levelling off at about two million a second
  across threads on Linux ([docs/performance.md](docs/performance.md)), the
  store that a host crash can damage with `[store] sync = false`, and at most
  80 services announced by a host to the peer group.

## 0.6.0 — 2026-11-17

The store format (`meta/schema_version` 2) and the plugin protocol (1) are
unchanged: clients and plugins of 0.5.0 keep working with this daemon. Upgrade
`libemfor` and the clients before you use `drain = true`, so that an older client
does not choose a drained backend (see below). A config that 0.5.0 accepted is
still accepted.

**Manual chapter 7 is split in two (both languages).** `07-dns.md` keeps the DNS
server, its answers, SRV records, forwarding and caching; the recipes for
nginx, HAProxy, Caddy, Prometheus and pf and the clients that ask for SRV
records themselves moved to `07-dns-recipes.md` (chapter 7b), so links to
`07-dns.md#using-it-with-nginx` and the like now point there. The chapter
numbers do not change.

**`examples/deploy/emfor-drain.sh` is safer.** `wait-ready` no longer returns
at the first `healthy`: a backend that has just stopped keeps that state for
`fall` x `interval` (6 s by default), so a drained backend that was stopped
could be put back dead. It now needs a check newer than the command and
`healthy` for SETTLE seconds in a row (third argument, default 10). `on` and
`off` refuse a backend line they cannot change (it must read
`{ addr = "..." },` with a space before the `}`) without touching the file, and
put the old file back when `check-config` refuses the new one. New:
`EMFOR_CONFIG` (passed as `--config`) and `EMFOR_SERVICE` (the service, when
two have the same address). `tests/deploy` has a case with the default
timings, and one for each refusal. Manual chapter 8 (both languages) lists
what to set up first, and the corrections of the review of chapters 7, 8 and
10: `emfor status` needs write access to the lock file, the `drained (checks:
…)` marker comes last, the upgrade order (clients first, `check-config` before
the restart), the metrics tables, and in chapters 7 and 10 the SERVFAIL cases,
the 1232-byte UDP cap, `include_dir` before the first table, `rise` and `fall`
of 1 instead of Consul's 0, and weights from 1 to 100.

**Using emfor with HAProxy.** Manual chapter 7 (both languages) has a section
for HAProxy: a `server-template` on emfor's SRV answers (`resolvers` with
`nameserver 127.0.0.1:5300`) fills its servers, and health and `drain` reach
HAProxy within a few seconds without a reload. It also says what HAProxy does
not take from the answer: SRV **priorities** and **weights** are ignored (so
`failover`, `weighted`, `locality` and `fastest` do not behave as for nginx),
and that after `SERVFAIL` HAProxy drops its servers after its `hold other`
time (30 s) and answers 503, where nginx keeps its last list. The slots of the
template limit the number of backends. `tests/haproxy/run.sh [image]` checks
all of it, the two ignored features included, and the Integrations workflow
runs it on `haproxy:lts` and `haproxy:2.8`. Checked with HAProxy 3.4.7 and 2.8.31.
The section also covers `mode tcp` (no difference), TLS to the backends (set
`sni`: without it 3.4.7 refuses the certificate and 2.8.31 accepts any
certificate the CA signed; `verifyhost` is not reliable) and several name
servers (HAProxy sends each query to all of them and uses the first reply;
with different answers the result varied from run to run, and requests got 503
after a slot came up with port 0, which on HAProxy 3.4.4 (FreeBSD) happened
with one name server as well; use one local `nameserver`);
`tests/haproxy/more.sh` checks the agreeing case, run by the same `run.sh`.

**Using emfor with nginx.** Manual chapter 7 (both languages) has a section
for nginx: from 1.27.3 the open-source nginx can take its upstream from emfor's
SRV answers (`server api.svc.emfor service=http resolve;` with `resolver
127.0.0.1:5300`), so health, `drain` and weights reach it within a few
seconds without a reload; the section also says what nginx does when emfor
answers `SERVFAIL` (it keeps its last list) and gives the variable
`proxy_pass` recipe for older nginx. `tests/nginx/run.sh [image]` checks it
on a given image, and the Integrations workflow runs it on `nginx:stable` and
`nginx:mainline`. That workflow runs every week and when emfor's DNS or
candidate code or these tests change, not on every push.
Checked with nginx 1.30.6, 1.31.8 and (older recipe only) 1.26.3. Not tried:
HTTPS upstreams, nginx Plus, several workers.
The section now also covers the `stream` module (TCP): the same `upstream`
works in a `stream` block, a connection already open to a drained backend is
not cut (it is cut when the backend is stopped), and a new connection to a
stopped backend goes to the next server. And it says that after a lookup has
failed (emfor answered `SERVFAIL`), nginx asks again only after
`resolver_timeout`, 30 seconds by default (about 26 seconds to follow emfor's new
answers), so the recipe now sets `resolver_timeout 1s` (about a second), for
both `http` and `stream`, with nginx 1.30.6 and 1.31.8. `tests/nginx/run.sh`
runs `tests/nginx/stream.sh` after `inside.sh`. Not tried for `stream`: UDP,
`ssl_preread`, `proxy_protocol`, nginx Plus. On FreeBSD 15.1 (nginx 1.30.6
package) both scripts passed by hand (about 25 seconds with the default
`resolver_timeout`, about 1 with `resolver_timeout 1s`); the package builds `stream` as a dynamic
module, so `nginx.conf` needs `load_module /usr/local/libexec/nginx/ngx_stream_module.so;`.

**Rolling deploy with drain (manual chapter 8, both languages).**
`examples/deploy/emfor-drain.sh` drains a backend in a `conf.d` file (one
backend per line), checks the config, reloads, and waits until emfor shows it
drained (`on`), waits until the connections to a port are quiet (`wait-idle`,
Linux, needs `ss`), waits until the checks say healthy (`wait-ready`), and
undrains (`off`). The chapter says what the waiting is for and what was seen:
a request in flight finishes after a drain and is cut after a plain stop;
nginx 1.30 keeps idle connections to its upstream, so "no connection" never
comes. `tests/deploy/run.sh [image]` checks it on nginx 1.30.6 and 1.31.8
(also in the Integrations workflow). On FreeBSD 15.1 it passed by hand with
`wait-idle` replaced by a fixed wait (`ss` is Linux only; the script says so
there). Not tried: HAProxy, HTTPS, clients with their own connection pool,
several emfor hosts.

**Clients that ask for SRV records themselves (manual chapter 7, both
languages).** MIT Kerberos (`dns_lookup_kdc`, the realm is the service name in
capitals), OpenLDAP (`ldapsearch -H 'ldap:///dc=ldap%2Cdc=svc%2Cdc=emfor'`, the
commas must be `%2C`) and PyMongo (`mongodb+srv://`, TLS is on by default) find
their servers through emfor's SRV answers and leave a server that fails its checks
or is drained; a `_udp` name gets `NXDOMAIN`; with `balance = "failover"` Kerberos
tries the primary first. `tests/srv/run.sh` checks them with the Debian
bookworm packages, against plain listeners. Not tried: a real KDC, LDAP or
MongoDB server, LDAPS, sssd, Samba, Active Directory names, other drivers.

**Nagios, Icinga and Zabbix (manual chapter 8, both languages).**
`examples/nagios/check_emfor.sh` gives the Nagios status of what `emfor status
--json` reports (CRITICAL for a stale or stopped daemon or a service with fewer
than `-c` healthy backends, WARNING below `-w`, UNKNOWN when emfor or the store
cannot be read; drained backends are left out of the counts; perfdata per
service). `examples/nagios/emfor-exec.sh` runs an existing Nagios plugin as an
`exec` check, adding `-H` and `-p` from `EMFOR_IP` and `EMFOR_PORT`; for emfor a
plugin's WARNING is down (`--warning up` changes that) and UNKNOWN is an error.
`tests/nagios/run.sh` checks both with a stand-in plugin. Not tried: the real
Monitoring Plugins, a Nagios or Icinga core, NRPE, Zabbix, FreeBSD.

**Using it with pf (FreeBSD; manual chapter 7, both languages).**
`examples/pf/emfor-pf-table.sh` asks emfor's DNS server for the SRV records of a
service every second and makes a pf table equal to the targets with the lowest
priority, so that an `rdr ... -> <api> round-robin` rule spreads connections
over the backends emfor offers, with no proxy. Health and `drain` reach the
table, a connection that is already open is not cut (pf keeps its state),
priorities give the table its failover, SRV weights are not used, an empty
answer empties the table (pf then drops new connections, so the client waits for
its own timeout; `EMPTY` puts an address where nothing listens there instead),
and when emfor does not answer the table is left alone. `tests/pf/run.sh`
checks it on FreeBSD 15.1 (by hand, as root; not in the CI). Not tried: IPv6,
`source-hash`, `daemon(8)`, many clients.

**Using it with Prometheus (manual chapter 7, both languages).**
`dns_sd_configs` of type `SRV` on emfor's answers gives Prometheus the healthy
backends of a service as scrape targets. The section says what that means: a
backend that fails its checks or is drained is no longer a target, so its `up`
series ends and `up == 0` never fires (alert on emfor's metrics, or keep a
static list for the scrape); a `failover` backup is scraped too; a
`backup = true` backend only when no primary is healthy; and the host
resolver must forward the whole zone, since `dns_sd_configs` cannot be given a
name server or port. `tests/prometheus/run.sh` checks it on Prometheus 3.16.0
(also in the Integrations workflow); on FreeBSD 15.1 the same script passed by
hand with Prometheus 2.55.1. Not tried: dnsmasq or unbound in front of emfor,
other versions, HTTPS targets, many targets.

**Using it with Caddy (manual chapter 7, both languages).** `reverse_proxy`
with `dynamic srv` takes its upstreams from emfor's SRV answers, so health and
`drain` reach Caddy without a reload. The section gives the Caddyfile and says
what each part is for: `resolvers` in both `dynamic srv` and `transport http`
(the second dials the names of the targets), `grace_period` (without it every
request fails when emfor answers `SERVFAIL`), `lb_try_duration` (without it a
backend that has just stopped loses requests). Caddy does not follow the SRV
weights, and follows priorities only with `lb_policy first`.
`tests/caddy/run.sh [image]` checks it on Caddy 2.11.9 (also in the
Integrations workflow). Not tried: HTTPS upstreams, Caddy's own health checks,
other policies, other versions, FreeBSD.

**deb and rpm packages, and a `packages/` directory.** The example FreeBSD
port moved from `examples/freebsd/` to `packages/freebsd/` (the same files;
update a link or a script that names the old path). `packages/build.sh`
builds a deb and an rpm in a container with an old glibc (Debian 11 and
later, Ubuntu 20.04 and later, RHEL 9 and relatives) into `packages/dist/`:
`emfor` and `emfor-check` under `/usr/bin`, the systemd unit, a config that
only sets `include_dir = "conf.d"` plus an empty `/etc/emfor/conf.d`, the
example config, and the `emfor` user (the deb enables and starts the
service, the rpm does not). They are built from this repository and not
published; they are not signed. They depend on `ca-certificates`: the http
check builds its client with the system's root certificates even for
`scheme = "http"`, and fails with "cannot build http client" without them.
Tested on arm64 in containers (Debian 12 and Rocky Linux 9): install, user
and modes, the daemon as the `emfor` user, remove, purge, upgrade over a
modified config; the deb also under systemd 252 as PID 1 in a Debian 12
container (enable and start by the postinst, the hardened unit with tcp, http,
exec and dns-plugin checks, reload, a refused conf.d file, restart, remove,
purge). Not tested: the rpm under systemd, x86-64 packages, a real host.

**`drain = true`: take a backend out of every choice.** A backend table can
set `drain = true`; after a reload the backend is never chosen: by no
`balance` method (`sticky` and `failover` included), not in the last tier of
an `open` service, not in DNS A, AAAA and SRV answers, not in a `fastest`
pool. Its checks keep running, so `emfor status` shows `drained (checks:
healthy)` and removing `drain` brings it back at once, in the state the
checks gave, without counting `rise` again. Draining and undraining start no slow
start themselves; a backend that recovered while drained ramps from that
recovery as usual. `emfor lookup --explain` lists it
as `drained`, and the metric `emfor_backend_drain` is 1 for it. When every
backend of a service is drained, lookups fail with `ALL_DOWN` and DNS
answers `SERVFAIL`, `open` or not. `drain` belongs to the host: it is not
sent to peers and not part of the service definition they compare. The
store format stays version 2: a drained backend is written as `unhealthy`
with the reason `drained`, plus the optional fields `drain` and
`checked_state`; an older client therefore skips it too, except in the last
tier of an `open` service when every backend is down, where it can still
choose it (upgrade `libemfor` first). There is no run-time command: edit the
config and reload.

**Fixes from a review of the whole system.** (1) `include_dir`: a
directory or fragment owned by anyone but root or the user running emfor is
refused (a link is judged by the file it points to), as one writable by
group or others already was; the file is checked after it is opened, not by
name. Run `emfor check-config` as the user the daemon runs as, or keep the
files owned by root. (2) A reload or shutdown no longer counts the plugin
requests it cancels as "no answer", so a healthy plugin shared by several
services is not killed and restarted when one of them is reloaded away. (3)
`emfor check-config` (exit 1) and `emfor lookup` (exit 3) report a write
error on standard output with a status instead of panicking (exit 101); a
closed pipe is not an error. (4) A `peers` `secret_file` that group or others can write is refused.
(5) A plugin's `validate` answer is bounded in bytes of its JSON line, so that a rejected reload cannot
make the daemon kill the running plugin. (6) The `check-config --show`
comments escape control characters in file names. (7) `boot` in a peer
message must be lowercase hex, as specified; a peer's `down` reason is cut
and escaped before it is logged; `meta/peers` writes no longer pile up while
commits fail; the DNS rate limiter sweeps a full table once a second, not
once per packet. (8) The metrics documentation lists the seventh peer reject
reason, `plaintext`. (9) `Client::for_store` (new in this release, for `emfor lookup`) exists only
with the `daemon-internal` feature, and `Client::new` is not public (the Rust
`Client` type itself was not exported before this release). Not changed, on purpose: the RADIUS `secret_file`,
`password_file` and `tls_key_file` still have no permission check (adding one
would stop installs that work today from starting); the Perl client hashes a
byte-string affinity key as Latin-1 text (documented: decode it first).

**`emfor check-config --show`: the merged config and where each value
comes from.** With `include_dir` the config is in several files; `--show`
checks it as `check-config` does and prints the merged config as TOML on
standard output, each value followed by `# <file>`, the file that last set
it (a list is set as a whole). The `config ok` and `read` lines go to
standard error, and `include_dir` is written as a comment (its files are
merged already), so the output can be saved anywhere and checked again; an invalid
config prints nothing on standard output and exits 2. Without `include_dir`
the output starts with one comment naming the main file. Built-in defaults
are not added and nothing is redacted (a plugin `command` is printed as
written). Without `--show` nothing changes. The comment format is for
people, not for scripts.

**`include_dir`: the config in several files.** `include_dir = "conf.d"` in
`emfor.toml` makes the daemon read the main file and then every `*.toml` file
of that directory in filename order (byte order: write `01-`, `10-`, `99-`),
a later file overriding an earlier one. Tables merge key by key; anything
else, lists such as `backends` included, is replaced by the later value. A
later file cannot remove a service or backend. `[store]` and `include_dir`
only work in the main file, because `emfor status` and `emfor lookup` read
only that file. The directory and its files must not be writable by group or
others (a fragment can declare a plugin command), and the directory must
exist, or the config is refused: at start the daemon exits 2, on a reload it
keeps the old config. Errors name their file (`file:line:column` for TOML
syntax errors, the file that set the key for the others, best effort when two
files contribute), `emfor check-config` lists the files it read when
`include_dir` is set, and the daemon logs the list at start and reload. The
main config file is not permission-checked, as before. Without `include_dir`
nothing changes. The FreeBSD port creates an empty `etc/emfor/conf.d`. Not
tested yet: the port build (`make stage check-plist`), macOS and FreeBSD
test runs.

**A chapter for people who come from HAProxy or Consul.** Chapter 10 of the
manual (both languages) translates an HAProxy backend and a Consul service
with an HTTP check into `emfor.toml`, option by option, says what has no
equivalent (least connections, retries, passive checks, taking a backend out
for maintenance, registration), and describes how to try emfor next to what
is running. The configuration examples were checked with
`emfor check-config`; the HAProxy and Consul options were checked against
their documentation as far as it could be read (the HAProxy `weight` range and
the `server` option defaults beyond `inter`, `rise` and `fall` were not).

**`emfor lookup`: what an application would get, and why.** A new command,
`emfor lookup <service> [--key <k>] [--explain] [--json] [--dns A|AAAA]`,
prints the backend a client library would give, for shell scripts and cron
jobs without a client. `--explain` shows whether the store is stale, the tier
the candidates come from, the reason of every backend that is out
(`unhealthy`, `unknown`, `last check failed`, `backup held back`, `not in the
pool`, `not at this site`, `stale`), slow start steps, and how `balance`
chooses; it does not advance any rotation. `failover` and `sticky` with a key
name their backend; the other methods list the candidates, since each run is
a new process with a random rotation start. `--dns A|AAAA` explains the
answer of the daemon's DNS server from the store (up to about a second
behind the daemon). `--json` is stable and only gains fields; exit status 0
answer, 1 no backend, 2 no such service or bad usage, 3 store unusable.
SRV answers are not explained.

Inside: the tiers of `healthy_or_all` are now computed by
`emfor_format::rules::explain_tiers`, which also gives the reasons (the
candidates are unchanged); `emfor-client` makes `Client` public with
`Client::for_store`, `explain` and `lookup_explained`; `emfor-daemon` depends
on `emfor-client`. No file is installed that was not before. The lookup
call, its error codes, `libemfor` and the other language clients are
unchanged.

**`emfor status` shows more of what decides a lookup.** The text output
(which is not a stable interface; `--json` and the exit status are
unchanged) has three additions:

- A backup backend is marked `backup`.
- A backend that is still `healthy` but whose last check failed is marked
  `last check failed`, before its reason. Lookups usually skip such a
  backend (not when every healthy backend is failing), so a `healthy` row
  with a reason no longer reads as "healthy and in use".
- When this host and the live members that have not left a service out
  number fewer than three, the group cannot vote, and every reason is this
  host's own. The `peers:` line then ends with `too few live members to
  vote` (only when this holds for every shown service that takes part in
  the group; `assigned_checkers` in `--json` has the per-backend answer).

The manual and `docs/deploy/daemon.md` now list every marker of a backend
row (`local-up` and `voted` were missing from the lists) and the `peers`
and `assigned_checkers` fields of `emfor status --json`, and say that the
age of a `voted` backend is the time its result was applied, not the time
this host last connected to it.

### Known limits

- FreeBSD has been tested on 15.1-RELEASE (arm64, in a VM): the tests, the
  rc.d script, the port with `make stage check-plist install`, the fork
  tests, and the nginx, HAProxy and pf recipes by hand. Not tested:
  poudriere, 13.x, 14.x, amd64 (the CI job covers 14.5 and 15.1 on amd64).
- HAProxy 3.4.4 on FreeBSD answered 503 for a while after a `server-template`
  slot came up with port 0, also with one name server; the cause is not
  known (the same test passes on Linux).
- The deb and rpm have been installed, upgraded and removed in containers
  (arm64) without systemd; not tested on x86-64 or under systemd, and they
  are not signed.
- The packages and the port are not in any repository: they are built from
  the source tree.
- Everything in 0.5.0's known limits that is not listed here has not
  changed: no forward secrecy for peer messages; the `ldap` plugin checked
  against Active Directory only without a certificate; lookup throughput
  across threads levels off at about two million a second on Linux
  ([docs/performance.md](docs/performance.md)); with `[store] sync = false` a
  host crash can damage the store; a host announces at most 80 services to
  the peer group. FreeBSD's libthr fork problem is worked around by
  `libemfor` as in 0.5.0
  ([docs/freebsd/](docs/freebsd/libthr-pshared-fork.md)).

## 0.5.0 — 2026-11-15

**Stricter validation: a config that 0.4.0 accepted can now be refused.**
`emfor check-config`, and so a start or a reload, now refuses options that
could never work and that 0.4.0 let through, to fail later: an `interval`
above `24h`, a `timeout` below `10ms`, an http `path` with `#` or `\`, an
exec or plugin `command` with a NUL, a user or password with a NUL where
the protocol cannot carry one (mysql, pgsql, amqp), an amqp password too
long for AMQP's first frame, a diameter list too long for one message, a
`ca_file` with no usable CA, and more (see Daemon and emfor-check). Run
`emfor check-config` with the new binary before you upgrade a host.

**Peer messages have a second encrypted format, `EMP3`**
(XChaCha20-Poly1305, which has no practical limit on the number of
messages per secret). Each member is sent the format it understands, so a group of
0.4.0 and 0.5.0 members works in any upgrade order without a
configuration change (see Daemon).

The store format (`meta/schema_version` 2) and the plugin protocol (1) are
unchanged. As with every release, install `libemfor` from the same release
as the daemon; its files are now `libemfor.so.0.5` and
`libemfor.0.5.dylib`.

The main additions are `EMP3`, `[peers] accept_plaintext` and
`previous_secret_file`, a DNS server that limits UDP responses per client
network and keeps answering while a commit is slow, plugins that are
restarted when they stop answering, and clients that no longer end the
application with `SIGBUS` on a truncated store or hang a forked child on
FreeBSD. The rest are fixes, most of them in `emfor-check` and the DNS
server.


### Daemon

- Peer messages have a new encrypted format, `EMP3`: XChaCha20-Poly1305
  with a 24-byte random nonce and a key of its own derived from the
  secret. `EMP2`'s 12-byte random nonce is safe for about 2^32 messages
  per secret, which a large group can send within days; a repeated nonce
  would let an observer read and forge messages. With `encrypt = true` the
  format is picked per member: every `EMP2` message now carries
  `"emp3": true` in its encrypted payload, and a member is sent `EMP3` once
  the latest message accepted from it is `EMP3` or such an `EMP2`, and
  `EMP2` otherwise (also after it sends `EMP1`), so members of this
  release use `EMP3` between each other and `EMP2` with 0.4.0 members. A
  group needs no configuration change to upgrade or to go back; a host
  going back to 0.4.0 drops `EMP3` messages for about its first second (see
  [Peer group](docs/manual/03-configuration.md#peers)).
- A store file shorter than LMDB records it (changed in place, or its
  tail lost in a power loss) is moved to `<path>.corrupt` at start like
  other damage, with a warning saying `truncated`. Before, reading it to
  check it ended the daemon with `SIGBUS`, again at every restart.
  After every commit the daemon extends the file with zero bytes to the
  length LMDB records, which LMDB itself can leave a few pages short, so
  clients never take a healthy store for a truncated one. A store an
  older emfor left short that way is moved aside on the first start
  after the upgrade (only the state history is lost).
- A plugin that stops answering is restarted. Until now only a plugin
  that exited or closed its stdout was restarted: one that kept running
  but answered nothing (stuck in a loop, deadlocked, stopped) left every
  check of its backends `error` for good, and the requests for it queued
  up without bound. Now, when the callers of 3 requests in a row give up
  waiting and no answer to any request arrives in between, the daemon
  logs that the plugin stopped answering, kills it and restarts it with
  the usual backoff. A plugin that answers within `timeout_ms` is never
  affected (see [Plugin protocol](docs/plugins/protocol-v1.md#rules)).
- A single key or value in the store that is not UTF-8 no longer blocks
  the daemon. Under `svc/` it made every commit fail from start-up on,
  so clients saw a stale store for good; under `hist/` it kept every
  service's history from loading. Such entries are now deleted, or
  discarded with a warning, on their own.
- `http` `host_header` must be a host with an optional port
  (`api.internal`, `api.internal:8443`, `[2001:db8::1]`). Values with
  spaces, a path or a scheme passed `check-config` but made every check
  down, or silently checked whatever host the name resolved to instead
  of the backend.
- State changes already queued when one is written are committed in the
  same transaction, so a burst of changes (a network split) costs one
  commit, not one per backend.
- The queues from checks to the peer task and to a plugin's stdin are
  bounded. A peer task that falls more than 4096 messages behind drops new
  `down` and `result` messages instead of holding them (counted in the new
  `emfor_peer_queue_dropped_total`, logged once a minute); checks never
  wait for it. A plugin that stops reading its stdin gets at most 1024
  waiting requests; further checks are `error` at once with
  `plugin <name> busy: it is not reading its requests` instead of each
  waiting for its timeout while memory grows.
- `tls_cert_file` and `tls_key_file` (the `diameter` plugin) are parsed
  again only when they change, like `ca_file`: an unchanged file costs one
  `stat` per check instead of a read and a parse, and a renewed one still
  takes effect at the next check. Parsed `ca_file`, certificate and key
  files that no check used for 10 minutes are released, so files removed
  from the config by reloads no longer stay in memory.
- The DNS server limits UDP responses to each client network (IPv4 /24,
  IPv6 /56) to `[dns] rate_limit` a second, 100 by default (`0` turns it
  off). An SRV answer can be many times the size of its query, so a server
  reachable from other hosts could be used to flood a third party with
  forged-source queries. Past the limit every other response is an empty
  truncated one, which makes a real client retry over TCP, and the rest
  are dropped; `emfor_dns_rate_limited_total` counts them. Loopback
  clients and TCP are never limited. At start the daemon now warns about
  each `[dns] listen` address that is not a loopback address.
- A slow commit no longer freezes DNS answers and `/metrics`. While the
  state store waited for the disk (`[store] sync = true`, or the kernel
  writing back), the daemon stopped applying check results, so DNS kept
  answering with the states from before the commit and the results
  queued up in memory. Results are now applied as they arrive; the
  changes made meanwhile are written together by the next commit, which
  starts as soon as the slow one ends.
- A reload that changes `interval` or `jitter` applies to the wait
  already under way. Before, going from `10m` to `2s` took up to 11
  minutes to apply.
- The 200ms checks while a backend is `unknown` stop after `rise + fall`
  in a row; results that never reach either count no longer check about
  5 times a second for good.
- `interval` is at most `24h` and `timeout` at least `10ms`. Larger
  intervals could panic the check task (with a huge `fall`), and a 1ms
  timeout gave plugins 0ms.
- `[store] map_size` is rounded up to a multiple of 64KiB. A size LMDB
  refuses (such as `"1048577"`) passed `check-config` and then stopped
  the daemon from starting.
- A check task that is restarted after a bug now records the backend's
  move to `unknown` as a transition (reason `check task restarted`);
  before, the stored state changed silently.
- The DNS server's view of a service is updated per backend instead of
  copying the whole service on every check.
- DNS over TCP serves at most 128 connections at once and closes a
  connection with no query for 5 seconds, so clients can no longer use
  up the daemon's file descriptors.
- If a DNS listener stops while the daemon runs, the daemon logs it and
  exits with status 70, so the service manager restarts it; before, DNS
  went silent.
- DNS answers BADVERS to EDNS versions above 0 and REFUSED to classes
  other than IN; before, a CH query got IN records.
- DNS compares names label by label: a label containing a `.` byte no
  longer puts a name outside the zone inside it.
- Over UDP, a reply whose single record or SOA does not fit (names near
  255 bytes) is truncated by emfor itself and keeps its EDNS record.
- Plugins run in a process group of their own. When a plugin exits, is
  stopped, or is killed because it stopped answering, the processes it
  started are killed too; before, they could outlive it.
- A plugin's stderr lines and invalid stdout lines are rate limited: up
  to 100 at once, then 10 a second each. The log notes how many lines
  were dropped, so a plugin writing in a loop can no longer fill the
  log.
- A `ca_file` is parsed again only when it changes (inode, size or
  times), not on every check. A replaced file still takes effect at the
  next check.
- http clients for checks (one per backend with a domain `host_header`)
  are built off the async worker threads, because building one reads the
  system CA store. The peer `secret_file` is read off them too.
- Documented: a connection that fails because this host has no route to
  the backend, or its own firewall blocks it, is `down`, not `error`.
  That has always been the behaviour.
- When a check task is restarted after a bug while its backend is
  `unknown`, the backend's latency is now cleared and its reason set to
  `check task restarted`, in the store and in DNS.
- A late result from the check task of a backend removed by a reload can
  no longer mark that backend healthy after a later reload adds it back.
  Each check task now has its own generation, and a backend keeps its
  state exactly while its task keeps running.
- `check-config` now refuses an http `path` with `#`, `\` or a control
  character. The request URL cut or rewrote these, so another path was
  checked.
- With `[dns]`, a service name in the zone must leave room for the SRV
  target name of each backend (`<ip label>.<service>`, at most 253
  characters). Before, such a service passed `check-config` and every
  SRV query for it got SERVFAIL.
- An exec or plugin `command` with a NUL in any element is refused; it
  could never be started.
- A tcp `ca_file` with no certificate usable as a CA is refused at
  validation instead of failing every check with `ca_file: no usable
  certificate`.
- On start, state history entries with a state this version does not
  know (left by a newer one) are dropped instead of discarding that
  service's whole history.

### Peers

- New `[peers] accept_plaintext` (default `true`, applied on reload).
  `false` drops every plaintext `EMP1` message without checking it,
  counted under the new reason `plaintext` of
  `emfor_peer_messages_rejected_total`, so a group whose members all
  encrypt no longer has to accept signed plaintext. It needs
  `encrypt = true`; `check-config` refuses it otherwise.
- A kept result counts once. A member kept another member's latest result
  for 3 of the sender's intervals and counted it at every one of its own
  check times in that span, so with `interval = "1s"` here and `"30s"` at
  the assigned checkers one `down` from each of two checkers moved
  `fall` up to about 90 times and marked a backend down that the checkers
  themselves still saw healthy. Now each result counts at one check time;
  a check time decided by votes alone needs a new vote, and an own check
  that only repeats counted `down` votes while it passes changes nothing
  but is still counted in `emfor_backend_checks_total`. With equal
  intervals most check times get new results, so little changes (see
  [spec peer-group](docs/spectra/specs/peer-group/spec.md)).
- New optional `[peers] previous_secret_file`: the secret `secret_file`
  held before its last change. A daemon restarted within 120 seconds of
  that change keeps signing with and accepting the old secret as if it
  had not restarted. Before, members whose file had not changed yet
  rejected it as `auth` until they changed. See
  [`[peers]`](docs/manual/03-configuration.md#peers).
- A second change of `secret_file` within 60 seconds of the first no
  longer signs for a minute with the intermediate secret, which members
  whose file had not changed did not know. The daemon keeps signing with
  the earlier one, and accepts every secret replaced in the last 120
  seconds.
- Peer messages that arrive out of order are accepted once, instead of
  being dropped as `replay`. An `EMP1` message whose tag does not match
  now counts as `auth` even when its payload is not JSON: the tag is
  checked before the payload is parsed. A message of a kind this version
  does not know is accepted (for liveness) even when it reuses a known
  field name with another type.
- A flood of datagrams from many source addresses no longer suppresses
  the warnings about real members' dropped messages.
- A `result` or `down` sent after a reload that changed `check`,
  `check_options` or `timeout` during the check now carries the check
  definition digest the check ran with, not the new one.

### emfor-check

- Reasons longer than 512 characters are cut to 512 followed by `…`
  before they are sent (the daemon keeps no more). A backend's long error
  text, such as a 70 KB redis `-ERR`, made the answer line longer than the
  daemon's 65536-byte limit, so the daemon restarted the plugin, again at
  every check of that backend.
- `mongodb`: a server asking for more than 1000000 SCRAM iterations is
  down with `auth: server asks for <n> SCRAM iterations, more than
  1000000`; one asking for 4294967295 held a worker thread for many
  minutes. The key derivation now runs off the async workers, so the
  check's timeout ends a slow login.
- `sip` over TCP or TLS: a response with a Content-Length near the
  largest 64-bit number made the plugin loop forever on the same
  provisional response, holding a worker thread at full CPU, with no
  timeout to end it. Such a response is now `down` with
  `query: response longer than 65536 bytes`.
- A check that panics is answered `error` with `check panicked:
  <message>` (emfor-plugin crate). Until now it sent no answer, so the
  daemon waited out the timeout.
- `mysql`: a NULL or non-integer answer to `SELECT 1` or
  `@@global.read_only` is down with `query: <query> answered <value>,
  want an integer`. Until now the check panicked and the backend ended
  up `unknown`.
- `mysql`: a check cut off by its timeout closes its connection within 1
  s. mysql_async's cleanup task waited with no limit for a server that
  stalled mid-result, leaking a task and a socket at every check.
- `mysql`: a CA certificate that cannot be used as a root is skipped, as
  in the other plugins, instead of failing every TLS handshake.
- `redis`: a reply over 2 MiB is down with `query: invalid reply: reply
  too long`, and a partly received reply is parsed again only after a
  line feed arrives.
- `mongodb`: a `hello` reply nesting documents more than 100 deep is
  down with `query: malformed reply`. A reply of about 8000 levels
  overflowed the stack and aborted the plugin.
- `mongodb`: validation refuses a `password_file` whose password is not
  printable ASCII. Until then such a service was `error` at every check.
- `quic`: HTTP/3 response headers are limited to 65536 bytes (h3 allowed
  any size).
- A `ca_file` with no certificate usable as a CA is refused at
  validation (`no usable certificate`), as the checks already did.
- diameter: validation builds the TLS client configuration with
  `tls_cert_file` and `tls_key_file`, so a key that does not belong to
  the certificate is reported on `tls_key_file` instead of failing every
  check.
- mysql and pgsql `user` and pgsql `database` and password must not
  contain NUL. The amqp `user` and password must not contain NUL (PLAIN
  separates them with NUL). A pgsql password file that gained a NUL
  after validation is `error` at the check instead of `down`. A mysql
  password may still contain NUL; the plugin documentation says when
  one fails to log in (`caching_sha2_password` without TLS).
- amqp: a password too long for the login to fit in AMQP's 4096-byte
  first frame is refused at validation, and is `error` at a check when
  the file grew since. Before, every check sent a frame the
  broker may refuse, and the backend could be down at every check.
- diameter: options whose Capabilities-Exchange-Request would not fit in
  Diameter's 24-bit message length are refused at validation. Before,
  the length was cut silently and every check sent a malformed request.
- sip `uri` and `from` must not contain `<` or `>`, which ended the
  To/From value early.
- sip, diameter, mongodb, amqp and ldap read messages through one shared
  framed reader (checked lengths, one size cap, EOF handling); reasons
  are unchanged. The ldap BER length check can no longer overflow on
  32-bit platforms.

### emfor status

- A truncated store makes `emfor status` print `cannot open store
  <path>: truncated: ...` and exit 2 instead of ending with `SIGBUS`.
- `emfor status | head -1` keeps the normal exit status instead of
  exiting 2 silently; other output write errors are printed.
- `--watch` opens the store again when the file is replaced, instead of
  showing the old file as stale forever.
- A record from a newer daemon is shown instead of failing: an unknown
  state as `unrecognized` (red), an unknown `on_all_down` as
  `on_all_down=unknown`.

### Clients

- A store file already shorter than LMDB records it when the client opens
  it makes lookups fail with `UNAVAILABLE` (the message says `truncated`)
  instead of ending the application with `SIGBUS`. A store changed in
  place while it is open can still do that: replace it with `mv`, never
  `cp` over it or `truncate` it.
- A running application keeps reading the store after the daemon is
  restarted with a larger `[store] map_size` and the store grows past
  the old size. Before, every lookup failed with `UNAVAILABLE`
  (`MDB_MAP_RESIZED`) until the application restarted.
- A child forked while other threads of the parent were looking up no
  longer hangs in its first lookup. On FreeBSD this did not hold at
  first: a child waited for ever, within the first few dozen forks of
  the fork test (measured on FreeBSD 15.1-RELEASE, arm64), on a lock of
  the threading library that a thread of the parent held inside LMDB at
  the fork; 0.4.0 has the same hang there (its tag, built and run with
  the same tests: 10 of 10 runs of the Rust test and 5 of 5 of the C
  test failed). On FreeBSD the client now makes `fork` wait until no lookup
  is inside the store (`pthread_atfork` handlers, registered on FreeBSD
  only), and `libemfor` can no longer be unloaded there, since the
  handlers stay registered. Lookup throughput did not change (measured
  with 1, 4 and 8 threads). The lock file and the daemon are the same.
  Not guarded: a `fork` from a signal handler that interrupted a lookup
  of the same thread (it returns, but the child can still hang), and other
  users of process-shared mutexes in the same process (see
  [Threads, processes and fork](docs/manual/06-clients.md#threads-processes-and-fork)).
- A store file that exists but cannot be opened is tried again at most
  once a second; lookups in between fail with the same `UNAVAILABLE`
  error. A missing store is still tried on every lookup.
- `emfor.h` no longer defines the internal macros `REPLACE_CHECK_MS` and
  `MAX_STICKY_WEIGHT`.
- Python: the library file named for this release (`libemfor.so.0.5`,
  `libemfor.0.5.dylib`) is tried before what `ctypes.util.find_library`
  finds, which may be another release's.
- C API: `emfor_lookup` called from a thread-local destructor during
  thread exit returns a status instead of aborting the process.
- A backend `state` or `on_all_down` value written by a newer daemon no
  longer makes the lookup fail with `INCOMPATIBLE`: an unknown state
  counts as `unhealthy`, an unknown `on_all_down` as `open`, so a later
  release can add such values without raising the store format version.

### Deployment

- The example systemd unit sets `LimitNOFILE=65536`.

### Development

- `tests/plugins/mysql.sh [version]` runs the `mysql` plugin's live tests
  against MySQL from the `mysql` Docker images (8.4 unless given), with
  the layout `tests/plugins/run.sh` uses for MariaDB. They pass on MySQL
  8.0 and 8.4, so the 0.4.0 known limit that the plugin was checked only
  against MariaDB no longer holds for those versions.
- `emfor-conformance` writes a new store just before each run of the
  lookup program, so slow runs earlier in a case cannot make a `fresh`
  store stale. A failure in a run longer than the staleness limit says
  so. An expected error now needs a non-empty message.
- Fuzz builds keep overflow checks and debug assertions on, and run each
  input on a 2 MiB stack like a tokio worker's; an integer overflow or a
  too-deep recursion is now a crash, as it would be in the daemon.
- New `dns` fuzz target for the DNS server's request handling and
  response size trimming.
- `peers.rs` is split into a `peers/` module (wire, crypto, stats,
  group, targets, task); the peer group's live members have one owner,
  and service digest lookups go through one function.

### Known limits

- FreeBSD has been tested on 15.1-RELEASE (arm64, in a VM): the tests,
  the rc.d script, the port with `make stage check-plist install`, and
  the fork tests. Not tested: poudriere, 13.x, 14.x, amd64 (the optional
  CI job covers 14.3 on amd64, and had not been run for this release).
- FreeBSD's threading library can hang a child forked while other threads
  use a process-shared mutex (LMDB's reader mutex is one), and can
  deadlock such a parent. `libemfor` works around it for its own lookups
  (see Clients; 0.4.0 has the problem). Not covered: other users of
  process-shared mutexes in the same process, a `fork` from a signal
  handler that interrupted a lookup of the same thread, and a
  `libemfor.a` linked statically into a module that is unloaded. A patch
  for libthr, tested on 15.1-RELEASE only, is in
  [docs/freebsd/](docs/freebsd/libthr-pshared-fork.md).
- Peer messages have no forward secrecy: whoever later gets
  `secret_file` can read recorded messages. Rotate the secret regularly.
- The `ldap` plugin has been checked against Active Directory only
  without a certificate and without a successful login.
- Unchanged from 0.1.0: lookup throughput across threads levels off at
  about two million a second on Linux
  ([docs/performance.md](docs/performance.md)).
- Unchanged from 0.2.0: with `[store] sync = false` (the default), a host
  crash can leave the store damaged; the daemon then sets it aside at the
  next start and the state history is lost.
- Unchanged from 0.3.0: a host announces at most 80 services left out of
  the peer group; the other members still count it as a candidate for
  the rest.

## 0.4.0 — 2026-11-14

**Breaking: the store format is version 2.** The daemon writes
`meta/schema_version` 2, which adds the backend field `backup`. Clients
and `emfor status` from this release read versions 1 and 2; older ones
fail every lookup on a version 2 store with `INCOMPATIBLE`. Upgrade the
clients on a host before the daemon (see
[Store format version](docs/manual/06-clients.md#store-format-version)).

**Peer messages are encrypted by default.** Members running 0.3.0 cannot
read them and drop them as `malformed`. To upgrade a peer group, set
`encrypt = false` in `[peers]` on each host as it is upgraded; once every
member runs this release, remove the line and reload each daemon.

**Breaking, on FreeBSD only: `examples/rc.d/emfor` is gone**, and the
example port keeps the store in `/var/db/emfor` (see Deployment).

The main additions are backup backends, slow start, a preference for
backends whose last check passed, sticky lookups that honour `weight`,
encrypted peer messages, and the `smtp`, `amqp`, `mongodb`, `grpc` and
`quic` plugins of `emfor-check`. The plugin protocol (1) is unchanged.
As with every release, install `libemfor` from the same release as the
daemon.

### Daemon

- Peer group messages are encrypted (`EMP2`: ChaCha20-Poly1305 with a key
  derived from `secret_file` by HKDF-SHA256 and a random nonce per
  message), so backend names, addresses and reasons no longer travel in
  the clear. New `[peers] encrypt` (default `true`, applied on reload):
  `false` sends the signed plaintext `EMP1` of 0.3.0. Both formats are
  accepted either way; with `encrypt = true` the daemon warns once a
  minute per member that still sends `EMP1`. A message that does not
  decrypt counts as `auth` in `emfor_peer_messages_rejected_total`.
  Secret rotation works as before. There is no forward secrecy: whoever
  later gets the secret can read recorded messages, so rotate it
  regularly. See [`[peers]`](docs/manual/03-configuration.md#peers).

- Backup backends: a backend table takes `backup = true`. Backups are
  used only while no other backend passes its checks: clients and the DNS
  server take the primaries whose last check passed, else the backups
  whose last check passed, else the healthy primaries, else the healthy
  backups, and `balance` works within that set; `fastest` decides which
  backends are fast among the primaries and among the backups
  separately. When no backend is
  healthy, `on_all_down` decides as before and backups count like the
  others. SRV answers list only the chosen set. At least one backend of a
  service must not be a backup, and `backup` is applied on reload. See
  [Backup backends](docs/manual/05-backend-selection.md#backup-backends).
- Clients and the DNS server leave out a healthy backend whose last
  check failed (its `reason` is set) while another healthy backend passed
  its last check, so a backend stops being chosen at its first failed
  check instead of after `fall` of them. When every healthy backend is
  failing, all of them are used as before. The store format is
  unchanged.
- `slow_start` (per service, or in `[defaults]`; `"0s"`, off, by
  default, else `1s` to `1h`): a backend that turns from unhealthy to
  healthy gets a growing share of traffic over that time, in 10 steps,
  instead of its full share at once. It applies to client lookups and
  DNS A/AAAA answers for every method but `failover` and `sticky` with a
  key, and to SRV weights. The store gains `slow_start_ms` on services
  and `recovered_at` on backends; clients that do not know them (as
  emfor-client 0.3.0 reading a version 1 store) give a recovered backend
  its full share at once. See
  [Slow start](docs/manual/05-backend-selection.md#slow-start).
- With `on_all_down = "open"` and no healthy backend, clients and the DNS
  server now use the `unknown` backends (not decided yet, or whose checks
  only give errors) before the `unhealthy` ones, which failed `fall`
  checks in a row: first the `unknown` ones whose last check passed, then
  every `unknown` one, then every backend as before. `closed` and a stale
  store are unchanged, and so is the store format; older clients still
  choose among all backends.
- The `http` check takes `expect_body`: text the response body must
  contain, for health endpoints that answer 200 either way. The body is
  read only when the status matches, up to 64 KiB.
- On macOS, `exec` check commands and plugins no longer inherit the
  daemon's sockets and pipes. A plugin could keep a check connection
  open for as long as it ran, so the backend never saw it closed.
- Peer groups notice a failure that only a member which is not one of the
  backend's assigned checkers sees sooner (the known limit of 0.3.0).
  Such a member now checks the backend itself at least every third
  `interval` instead of every fifth, and when its own check fails while
  the assigned checkers see the backend up it starts a fast recheck run
  (every 200 ms, up to `fall` checks), as after a peer's `down` report.
  With the defaults the backend is down there after at most about 6.4
  seconds instead of about 14 (estimated from the schedule; 6 without a
  group). In exchange a backend gets about 3 + (N − 3) / 3 checks per
  `interval` from N members instead of 3 + (N − 3) / 5. Measured with
  `interval = "2s"` and `fall = 3`: 0.8 to 5.8 seconds, 3.3 seconds
  median, over 12 failures started at different points of the schedule.
### Clients

- **Behaviour change:** `balance = "sticky"` with an affinity key now
  honours `weight`: a backend of weight w gets w shares of the keys. Its
  value is the highest of `MD5(key + id)` and `MD5(key + id + "#" + i)`
  for i from 1 to w − 1, integers only, so every host and language still
  picks the same backend for a key. With every weight 1 nothing changes.
  A sticky service that already sets other weights moves some keys when
  its clients are upgraded, and old and new clients pick differently for
  those keys meanwhile, so upgrade the clients of such a service
  together. Raising a weight only moves keys to that backend; slow start
  does not apply, and a weight above 100 in the store counts as 100. A lookup costs one MD5 per unit of weight: 0.8 µs for 10
  backends of weight 1, 72 µs for 10 of weight 100 (Apple M4 Max). The
  Rust API adds `testing::rendezvous_pick_weighted`. See
  [sticky](docs/manual/05-backend-selection.md#sticky).

### emfor-check

- `role = "replica"` for `mysql` and `pgsql`, and for all three database
  plugins it now means a replica that is replicating: a redis replica
  whose link to its master is `connected`, a MySQL or MariaDB replica
  whose IO and SQL threads both run, a PostgreSQL standby with a WAL
  receiver. Otherwise the backend is down with a `replication: ` reason.
  **A redis replica that was up with `role = "replica"` while its link
  was down is now down.**
- `max_lag`: with `role = "replica"`, the seconds a replica may be behind
  before it is down. See [Replicas](docs/deploy/plugins.md#replicas) for
  what each plugin measures and the rights the checks need.
- `emfor-check smtp` checks SMTP servers: the greeting must be 220 and
  `EHLO` must answer 250, on a new connection, optionally upgraded with
  `STARTTLS` (`starttls = true`) or TLS from the start (`tls = true`,
  port 465); then it sends `QUIT`. It never logs in or sends mail. It is
  down with `greeting: `, `ehlo: ` or `tls: STARTTLS not offered`. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md#smtp).
- `emfor-check amqp` checks AMQP 0-9-1 brokers such as RabbitMQ: a
  `PLAIN` login and Connection.Open of `vhost` on a new connection, over
  plaintext or TLS, then a normal Connection.Close. It is down with
  `auth: 403 ACCESS_REFUSED - …` for a rejected login and
  `vhost: 530 NOT_ALLOWED - …` for a vhost the user cannot open. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md#amqp).
- `emfor-check mongodb` checks MongoDB 4.4 and later: `hello` on a new
  connection, plaintext or TLS, an optional SCRAM-SHA-256 login (`user`,
  `password_file`, `auth_source`), and `role = "primary"` (a replica set
  primary, a standalone server or mongos) or `role = "secondary"`, so
  `balance = "failover"` follows the replica set's primary. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md#mongodb).
- `emfor-check grpc` checks gRPC services with the standard health
  service: `grpc.health.v1.Health/Check` over HTTP/2, plaintext or TLS
  with ALPN `h2`, is up when it answers `SERVING`. It is down with
  `status: NOT_SERVING`, `grpc: 12 UNIMPLEMENTED` (no health service) or
  `grpc: 5 NOT_FOUND: …` (an unknown `service`). See
  [docs/deploy/plugins.md](docs/deploy/plugins.md#grpc).
- `emfor-check quic` checks QUIC servers over UDP: a new QUIC version 1
  handshake on every check, without 0-RTT, offering the ALPN values of
  `alpn` (default `["h3"]`) and verifying the certificate (`tls_verify`,
  `server_name`, `ca_file`; always TLS 1.3). It is up when the handshake
  completes. With `http3 = true` it also sends an HTTP/3 `GET` for `path`
  and judges `expect_status` and `expect_body` like the built-in `http`
  check. It is down with `quic: version negotiation failed`, `tls: …`
  (for example `tls: no application protocol (ALPN)`),
  `quic: closed by peer: <code>[: <reason>]`, `quic: stateless reset`,
  `query: HTTP/3: …`, `unexpected status <n>` or `expect_body: got "…"`.
  UDP has no "connection refused", so a closed port or a firewall that
  drops UDP is a `timeout`. The plugin uses quinn 0.11, h3 0.0.8 and
  h3-quinn 0.0.10, which make the `emfor-check` release binary about
  1.3 MiB (13%) larger, 11.2 MiB on macOS arm64; the daemon does not
  link them. See [docs/deploy/plugins.md](docs/deploy/plugins.md#quic).
- `ldap` reasons no longer end with a NUL byte when the server is Active
  Directory, which ends its diagnostic message with one: a wrong password
  is now `auth: 49 invalidCredentials: 80090308: LdapErr: …, data 52e, …`.
- A server that closes or resets the connection during the TLS handshake
  is down with `tls: connection closed during the TLS handshake (does the
  server have a certificate?)` instead of `tls: tls handshake eof` or
  `tls: Connection reset by peer (os error 54)`. Active Directory does
  this on port 636 when it has no certificate. The same reason applies to
  the daemon's `tcp` check with `tls = true`.

### Deployment

- The FreeBSD rc.d script starts `daemon(8)` with `-f`. Without it,
  `daemon(8)` and emfor kept the terminal or SSH session that ran
  `service emfor start`, so that session never closed. The rc.d script,
  the port and the tests have now run on FreeBSD 15.1-RELEASE (arm64).
- The example FreeBSD port puts the store in `/var/db/emfor`, where
  FreeBSD keeps daemon state, instead of `/var/lib/emfor`: it creates that
  directory, and its sample config sets `[store] path =
  "/var/db/emfor/state.mdb"`. The daemon's and the clients' default stay
  `/var/lib/emfor/state.mdb`, so applications on the host set
  `EMFOR_STORE`. After updating an installed port, move the store or keep
  the old `[store] path`; the history is all it holds.
- `examples/rc.d/emfor` is gone. The port's
  `examples/freebsd/files/emfor.in` is the only rc.d script; to use it
  without the port, fill in `%%PREFIX%%` (chapter 2 of the manual shows
  the command). Its `emfor_user` defaults to `emfor`, not `root`, so
  create that user or set `emfor_user`.

### Documentation

- The operations chapter of the manual says what a host crash loses with
  `[store] sync = false` (the state history only) and how to keep the
  store on a tmpfs ([Keeping the store in
  memory](docs/manual/08-operations.md#keeping-the-store-in-memory)).
- [docs/deploy/plugins.md](docs/deploy/plugins.md) says which servers
  each plugin was checked against, and what was checked by hand against
  Active Directory.

### Development

- cargo-fuzz targets for plugin answers, peer messages, metrics, plugin
  lines and the config ([fuzz/](fuzz/README.md)); RELEASING.md runs each
  for 10 minutes before a release.

### Known limits

- FreeBSD has been tested on 15.1-RELEASE (arm64, in a VM), the port with
  `make stage check-plist install`; not with poudriere, on 14.x or on
  amd64.
- Peer messages have no forward secrecy: whoever later gets
  `secret_file` can read recorded messages. Rotate the secret regularly.
- The `ldap` plugin has been checked against Active Directory only
  without a certificate and without a successful login; the `mysql`
  plugin only against MariaDB.
- Unchanged from 0.1.0: lookup throughput across threads levels off at
  about two million a second on Linux
  ([docs/performance.md](docs/performance.md)).
- Unchanged from 0.2.0: with `[store] sync = false` (the default), a host
  crash can leave the store damaged; the daemon then sets it aside at the
  next start and the state history is lost.
- Unchanged from 0.3.0: a host announces at most 80 services left out of
  the peer group; the other members still count it as a candidate for
  the rest.

## 0.3.0 — 2026-11-14

**Breaking, on FreeBSD only: the rc.d script keeps its pid files in
`/var/run/emfor/`.** Scripts that read `/var/run/emfor.child.pid` must read
`/var/run/emfor/emfor.child.pid`, and installed copies of
`examples/rc.d/emfor` must be replaced (see
Deployment). Nothing else needs a change: configs, commands and the
`--json` output of 0.2.0 work as before.

The main addition is peer groups: the daemons of one site can pass
backend failures on, vote on a backend's state and split the checks
between them. Without a `[peers]` table the daemon behaves as in 0.2.0.
The store format (`meta/schema_version` 1) and the plugin protocol (1) are
unchanged; the new store key `meta/peers` is read only by `emfor status`.
As with every release, install `libemfor` from the same release as the
daemon.

### Daemon

- New optional `[peers]` table: the emfor daemons of one `site` that list
  each other form a peer group. Members send each other a heartbeat every
  second over UDP, signed with HMAC-SHA256 using the secret in
  `secret_file`. When a member sees a backend go from healthy to unhealthy
  it tells the others, which recheck that backend at once and every 200 ms
  (up to `fall` checks) instead of waiting for their next interval. A
  report never changes a backend's state by itself. Reports are shared
  only for services whose `check`, `check_options` and `timeout` match.
  New metrics `emfor_peer_up`, `emfor_peer_messages_rejected_total` and
  `emfor_peer_notifications_total`. Without `[peers]` nothing changes.
  See
  [docs/manual/03-configuration.md](docs/manual/03-configuration.md#peers)
  and [docs/deploy/daemon.md](docs/deploy/daemon.md).
- Majority vote: with three or more live members, each backend has three
  assigned checkers, chosen by rendezvous hashing over the live members.
  They send their own check results to the others, and two `down` votes
  mark the backend down on every member, also where its own check passes;
  the reason then reads `peers 2/3: …`, and a failure only this host sees
  reads `local: …`. With fewer members or no recent vote each daemon
  decides from its own checks as before. `emfor status` shows a `peers:`
  line, members whose check definition differs, and the marker `local-up`;
  `--json` has `peers`, from the new store key `meta/peers` (format
  version stays 1, clients ignore it). New metrics
  `emfor_peer_results_total` and `emfor_peer_disagreements`.
- Split checks: a member that is not one of a backend's assigned checkers
  no longer checks it every interval. While two assigned checkers agree
  their results decide (`up`, or `down` with `peers 2/3: …`); it still
  checks the backend itself, with the service's own check, at least every
  fifth interval, every interval while its own check fails, and whenever
  the votes do not agree. A failure only such a member sees is noticed up
  to about five intervals later. New metric
  `emfor_peer_checks_skipped_total`.
- New setting `peers` (default `true`), per service or in `[defaults]`:
  `peers = false` leaves a service out of the peer group on this host. It
  sends no reports or results for it, ignores those it receives, and
  decides from its own checks only; a reload applies it and keeps the
  backends' state. `meta/peers` lists such services in `services_off`.
  The host announces those services in its heartbeats (`off`: the first
  4 bytes of SHA-256 of each name, as 8 hex digits, at most 80; with more
  it logs a warning), and the other members leave it out when choosing
  those services' assigned checkers, so each host can set it on its own.
  Each entry of `members` in `meta/peers` has `services_off` with the
  services that member leaves out, and `emfor status` uses it for `voted`
  and `assigned_checkers`.

### emfor status

- `emfor status` marks backends this daemon is not an assigned checker of
  with `voted`, adds `checks N/M backends here` to the `peers:` line when
  there are any, and `--json` has `assigned_checkers` (each backend's
  assigned checkers, worked out from `meta/peers`).
- `emfor status` shows, after the `peers:` line, one line per member that
  leaves shown services out of the peer group:
  `peers: 10.0.0.6:5302 leaves out api.svc.emfor db.svc.emfor`. Only the
  services shown are listed (so `--service` narrows it); `--json` is
  unchanged.
- `emfor status --watch` scrolls when the services and recent changes do
  not fit in the terminal: the `store:` and `daemon:` lines stay at the
  top, PgUp/PgDn (or Space) move one screen, Up/Down one line, Home/End
  to the start or end, and the last row shows which lines are on screen.
  Lines wider than the terminal are cut instead of wrapped. `q` or Ctrl-C
  ends the watch, and the terminal is restored also after a crash. When
  it cannot install its signal handlers it now exits 2 instead of 0.

### emfor-check

- `emfor-check dns` checks DNS servers: it sends one query (`name`,
  `type`, over UDP or TCP) and is up when the response code is one of
  `expect_rcode` (default `NOERROR`) and, with `expect_answer = true`, the
  answer has a record of the asked type. Over UDP the query is sent again
  once at half of the `timeout`. Reasons start with `rcode: `, `answer: `,
  `query: `, `connect: ` or `timeout`. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md).
- `emfor-check radius` checks RADIUS servers: it sends a Status-Server
  (RFC 5997) by default, or an Access-Request with PAP for a test
  account, with Message-Authenticator first, and is up when the server
  answers with an accept signed with the shared secret from
  `secret_file`. Reasons start with `auth: `, `query: `, `connect: ` or
  `timeout`; servers that check Message-Authenticator, such as
  FreeRADIUS, do not answer a request made with the wrong secret, which
  then shows as `timeout`. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md).
- `emfor-check sip` checks SIP servers with an OPTIONS request over UDP,
  TCP or TLS, and is up when the final status code is in
  `expect_status`, by default 200 to 499: a proxy that answers 404 or
  407 is working, while 503 (overload, maintenance) and other 5xx and
  6xx codes are down with `status: <code> <reason>`. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md).
- `emfor-check diameter` checks Diameter nodes (HSS, PCRF, OCS, DRA)
  over TCP or TLS: a capabilities exchange and a device watchdog on a
  new connection, then a Disconnect-Peer-Request. It is down with the
  Result-Code and its RFC 6733 name, such as
  `cea: 3010 DIAMETER_UNKNOWN_PEER` or
  `cea: 5010 DIAMETER_NO_COMMON_APPLICATION`. TLS can present a client
  certificate (`tls_cert_file`, `tls_key_file`), which nodes such as
  freeDiameter require. See
  [docs/deploy/plugins.md](docs/deploy/plugins.md).

### Deployment

- The FreeBSD rc.d script failed to start emfor with any `emfor_user`
  other than `root`, such as the port's default `emfor`: `daemon: pidfile
  ``/var/run/emfor.child.pid'': Permission denied`. rc.subr runs the whole
  command as `${name}_user`, the daemon(8) supervisor included, and that
  user cannot write `/var/run`. The pid files are now in `/var/run/emfor/`,
  which `service emfor start` creates owned by `emfor_user`, and daemon(8)
  no longer gets `-u` (it needs root). Replace installed copies of
  `examples/rc.d/emfor`; scripts that read
  `/var/run/emfor.child.pid` read `/var/run/emfor/emfor.child.pid` now.

### Documentation

- A user manual in English ([docs/manual](docs/manual/README.md)) and
  Traditional Chinese ([docs/manual.zh_TW](docs/manual.zh_TW/README.md)):
  concepts, installation, configuration, health checks, backend
  selection, clients, DNS, operations and troubleshooting.
- [SECURITY.md](SECURITY.md) (how to report a vulnerability),
  [CONTRIBUTING.md](CONTRIBUTING.md) and
  [docs/compatibility.md](docs/compatibility.md), which says which
  interfaces stay stable across releases.

### Known limits

- Unchanged from 0.2.0: FreeBSD has not been tested on a host yet, peer
  groups included ([tests/resolver/freebsd.sh](tests/resolver/freebsd.sh)
  checks the daemon, the rc.d script and the port example there).
- Unchanged from 0.1.0: lookup throughput across threads levels off at
  about two million a second on Linux
  ([docs/performance.md](docs/performance.md)).
- Unchanged from 0.2.0: with `[store] sync = false` (the default), a host
  crash can leave the store damaged; the daemon then sets it aside at the
  next start and the state history is lost.
- In a peer group, a failure that only a member which is not one of the
  backend's assigned checkers sees is noticed there up to about five
  intervals later than without a group.
- A host announces at most 80 services left out of the peer group; the
  other members still count it as a candidate for the rest.

## 0.2.0 — 2026-11-13

**Breaking: the daemon is started with `emfor server`.** `emfor` without a
subcommand now only prints its usage and exits 2, so running it to see the
options no longer starts a second daemon. When upgrading from 0.1.x, change
the service definition before restarting:

| 0.1.x | 0.2.0 |
| --- | --- |
| `emfor --config X` | `emfor server --config X` |
| `emfor --check-config --config X` | `emfor check-config --config X` |

`--check-config` now only prints `--check-config was replaced by "emfor
check-config"` and exits 2. `emfor status` is unchanged.
`examples/rc.d/emfor`,
[examples/systemd/emfor.service](examples/systemd/emfor.service) and the
FreeBSD port example use the new commands; copies of the 0.1.x versions
must be replaced. See [docs/deploy/daemon.md](docs/deploy/daemon.md#commands).

The store format (`meta/schema_version` 1) and the plugin protocol (1) are
unchanged. As with every release, install `libemfor` from the same release
as the daemon: the daemon and the clients must also agree on the lock
file's reader slots (below).

### Daemon

- **The store is no longer flushed to disk on every commit.** The new
  `[store] sync` setting defaults to `false` (LMDB's `MDB_NOSYNC`): a
  stalled disk could make the heartbeat late and every client on the host
  treat the store as stale. The store is rewritten on every start, so
  nothing in it needs to survive a host crash. Set `sync = true` to keep the
  old behavior. Commits now run on a separate thread.
- When the daemon starts and finds the store damaged (`MDB_CORRUPTED`,
  `MDB_PAGE_NOTFOUND` or `MDB_INVALID`, as after a power loss without
  flushing), it moves the file to `<path>.corrupt`, deletes the lock file,
  and starts with a new store instead of exiting. The state history of
  `emfor status --history` is lost with it. See
  [docs/deploy/daemon.md](docs/deploy/daemon.md#the-store-and-the-disk).
- An application process killed in the middle of a lookup (SIGKILL, OOM,
  a crash) left its LMDB reader slot taken. Each such slot kept every page
  freed after it from being reused, so the store grew until commits failed
  with `MDB_MAP_FULL`, every client then saw a stale store, and restarting
  the daemon did not help while applications kept the store open. The
  daemon now frees these slots when it opens the store, about once a minute
  after that, and right after a failed commit, and logs how many it freed.
- The store's lock file has 1024 reader slots instead of LMDB's default
  of 126. The daemon and every client ask for the same number, since the
  process that opens the store first sizes the lock file.
- While a backend's state is `unknown` (after a start, a reload that adds
  it, or a run of errors) and a check returns `up` or `down`, the next check
  runs after `min(interval, 200ms)` instead of `interval`, and the first
  check starts within that time too. With `interval = "2s"` and `rise = 2`,
  backends are known within about half a second of a start instead of 2 to
  4 seconds, during which services with `on_all_down = "closed"` answered
  `ALL_DOWN`.
- Check reasons are escaped and bounded before they reach the store, the
  logs and `emfor status`: tab, CR and LF become `\t`, `\r`, `\n`, other
  control characters `\u{1b}` and the like, and a reason longer than 512
  characters is cut and ends in `…`. A backend or plugin could send
  terminal escape sequences, or reasons large enough to slow every lookup.
- A plugin line longer than 65536 bytes no longer grows the daemon's memory
  without bound: on stdout the plugin is stopped and restarted as if it had
  exited; on stderr the rest of the line is discarded.
- Signals: `emfor server` installs its signal handlers before it loads the
  config. Loading starts plugins and can take seconds; a SIGHUP in that
  time (a `service emfor reload` or config management reloading right after
  a start) used to kill the daemon, and now reloads once it has started. A
  SIGTERM or SIGINT while loading at start, or during a reload, ends the
  loading at once (a reload is then not applied) and the daemon exits 0,
  instead of waiting up to about 10 seconds for slow plugins.
- If the state writer stopped while the daemon ran, the daemon kept running
  without a heartbeat and every client saw a stale store; it now exits with
  status 70 (`EX_SOFTWARE`), which the systemd unit restarts. A backend
  check task that stopped left its backend in its last state; it is now
  started again from `unknown`, at once and then after 1s, 2s, 4s and so on
  up to 60s if it keeps stopping. Both only happen through a bug (a panic).
- A `[dns] zone` longer than 242 characters made the daemon panic on every
  query in the zone: the SOA name `hostmaster.<zone>` went past the
  253-character limit. Such a zone is now a config error.
- `/metrics` reports the store and the plugins:
  `emfor_store_last_commit_timestamp_seconds`, `emfor_store_used_bytes`
  and `emfor_store_map_size_bytes` (commits fail with `MDB_MAP_FULL` when
  the used bytes reach the map size), and `emfor_plugin_up` and
  `emfor_plugin_restarts_total` per plugin. Before, a crashing plugin showed
  only as `error` checks.
- The `http` checker shares one HTTP client among a service's backends
  unless `host_header` is a domain name (which needs one client per
  backend to connect to it), and no longer builds clients while holding a
  lock.
- `emfor status --watch` restored the terminal only on Ctrl-C. Killed, or
  ended by a closed ssh session (SIGHUP), it left the terminal on the
  alternate screen with the cursor hidden.

### Clients

- Applications kept reading the old store file after it was replaced (the
  daemon moving a damaged store aside, or the file deleted and created
  again), so they saw a stale store until they were restarted. A lookup
  that finds the store stale, or fails with an error other than `ALL_DOWN`
  from a fresh store, now checks whether the store path holds another file,
  at most once every 100 ms per process, and switches to it. When the new
  file cannot be opened yet, lookups keep using the old one. This covers
  every client library.
- Lookups take read locks only, so lookups on many threads no longer queue
  on a mutex, and a round-robin lookup no longer allocates the service name
  each time. Failing and stale lookups run about as fast as successful
  ones.
- The Python client looked for `libemfor.so.0`, a name libemfor is never
  installed under, so with only the runtime library installed (no
  `libemfor.so` symlink, not in the `ldconfig` cache) `import emfor`
  failed. It now looks for the versioned names derived from
  `emfor.__version__`: `libemfor.so.0.2` and `libemfor.0.2.dylib` for 0.2.x.

### Deployment

- The FreeBSD rc.d script has `daemon(8)` start `emfor` again 2 seconds
  after it exits, like `Restart=on-failure` in the systemd unit. The
  supervisor's pid is in `/var/run/emfor.pid` and emfor's in
  `/var/run/emfor.child.pid`. `service emfor reload` checks the config first
  and fails without touching the daemon when it is invalid.
- `service emfor configtest`, which the rc.d script also runs before
  starting, checked the config as root and so started the config's plugins
  as root even with `emfor_user` set. It now runs as `emfor_user`.
  Replace copies of `examples/rc.d/emfor`.
- The example FreeBSD port installs the rc.d script with `USE_RC_SUBR`
  from `files/emfor.in`; a test keeps it in step with
  `examples/rc.d/emfor`.
- The systemd unit and [docs/deploy/daemon.md](docs/deploy/daemon.md) use
  `/usr/local/bin/emfor`, where `cargo install` and the FreeBSD port put
  it, instead of `/usr/local/sbin/emfor`. Change the unit's paths if you
  installed to `sbin`.
- The docs spell out what the default `[store] lock_file_mode = "0666"`
  allows: any local user can write the lock file and so stop the daemon's
  commits or disturb lookups. See "Who can use the store" in
  [docs/deploy/daemon.md](docs/deploy/daemon.md#who-can-use-the-store) for
  limiting the store to a group. The default is unchanged.

### Known limits

- FreeBSD has not been tested on a host yet: neither the daemon nor the
  rc.d script and the port example have run there
  ([tests/resolver/freebsd.sh](tests/resolver/freebsd.sh) checks them).
- Unchanged from 0.1.0: lookup throughput across threads levels off at
  about two million a second on Linux
  ([docs/performance.md](docs/performance.md)).
- With `[store] sync = false` (the default), a host crash can leave the
  store damaged; the daemon then sets it aside at the next start and the
  state history is lost.

## 0.1.1 — 2026-11-13

The repository moved to `github.com/embark-systems/emfor`. The daemon,
`emfor-check`, the store format and the clients behave as in 0.1.0. As
with every release, install `libemfor` from the same release as the
daemon.

### Packaging

- `cargo install --path crates/emfor-daemon` installs only `emfor`. In
  0.1.0 it also installed `emfor-test-plugin`, a plugin used only by
  emfor's own tests; it is now built only with the `test-plugin` feature.
- [docs/deploy/daemon.md](docs/deploy/daemon.md) gives the `cargo install`
  commands for `crates/emfor-daemon` and `crates/emfor-check`, including
  for packaging systems that run `cargo install` per crate. The repository
  root is a workspace, so `cargo install --path .` fails.

### Clients

- The Go module path is `github.com/embark-systems/emfor/clients/go`
  (was `github.com/vanillahsu/emfor/clients/go`). Its versions are tags
  `clients/go/vX.Y.Z`:
  `go get github.com/embark-systems/emfor/clients/go@v0.1.1`.

### Development

- [RELEASING.md](RELEASING.md) lists the steps of a release; a test checks
  that the Python, Perl, PHP and Go clients carry the workspace version.
- `tests/clients/Dockerfile` describes the Debian image the local checks
  run in.

### Known limits

- Unchanged from 0.1.0: FreeBSD has not been tested on a host yet, and
  lookup throughput across threads levels off at about two million a
  second on Linux ([docs/performance.md](docs/performance.md)).

## 0.1.0 — 2026-11-13

The first release. The daemon, `emfor-check` and every client come from
this one version; `libemfor` and the clients built on it must be upgraded
together with the daemon (they share its LMDB build).

### Daemon

- Health checks: `tcp` with optional `send` / `expect` and TLS,
  `http` / `https`, `exec` for Nagios-style scripts, and long-running
  plugins speaking [protocol v1](docs/plugins/protocol-v1.md). Per-service
  `interval`, `timeout`, `rise`, `fall` and `jitter`, with `[defaults]`.
- State store: a local LMDB file, record format version 1, with a
  heartbeat so readers notice a daemon that stopped. Backend state,
  latency, the last failure reason and the last 20 state changes per
  backend.
- Balance methods: `round-robin`, `sticky` (rendezvous hashing on an
  affinity key), `failover`, `weighted`, `locality` (same `site` first) and
  `fastest` (backends within a latency margin of the quickest).
  `on_all_down = "open"` or `"closed"` decides what an all-down service
  returns.
- DNS server (optional `[dns]`): A, AAAA and SRV answers for its own zone
  (default `svc.emfor`), meant to sit behind the host's resolver; a warning
  when a service's backends use different ports.
- `/metrics` (optional `[metrics]`): Prometheus metrics for the daemon,
  every service and backend.
- `emfor status`: the daemon's state, every service and backend, recent
  state changes and flapping backends; `--service`, `--json` and `--watch`.
- `SIGHUP` reloads the config when it is fully valid; `--check-config`
  checks a config without running.
- `EMFOR_PREFIX` at build time sets the default config path
  (`/etc/emfor/emfor.toml` without it).

### emfor-check

- Plugins for redis, MySQL / MariaDB, PostgreSQL and LDAP, with TLS.
- The `emfor-plugin` crate for writing plugins in Rust.

### Clients

- One implementation in Rust (`emfor-client`), also built with cargo-c as
  the C library `libemfor`.
- Go, Python, Perl and PHP clients wrapping `libemfor`.
- Every client returns `ip:port` or one of the error codes `UNAVAILABLE`,
  `INCOMPATIBLE`, `NOT_FOUND` and `ALL_DOWN`, checked against shared
  conformance data (`tests/conformance/v1`). Configured only by
  `EMFOR_STORE` and `EMFOR_MAX_STALENESS`; safe across threads and `fork`.
- A lookup takes about 1 µs; see [docs/performance.md](docs/performance.md).

### Deployment

- Guides for the daemon, systemd, metrics and alerting
  ([docs/deploy/daemon.md](docs/deploy/daemon.md)), for forwarding the DNS
  zone from dnsmasq, unbound, systemd-resolved and macOS
  ([docs/deploy/dns-resolver.md](docs/deploy/dns-resolver.md)), and for
  `emfor-check` ([docs/deploy/plugins.md](docs/deploy/plugins.md)).
- Examples: a fully commented config, a systemd unit (run under systemd
  257), a FreeBSD rc.d script, and Prometheus alerting rules with promtool
  tests.

### Known limits

- FreeBSD is a deployment platform but has not been tested on a host yet;
  the CI job that covers it is run by hand and has not passed yet.
- Lookup throughput across threads levels off at about two million a
  second on Linux; see [docs/performance.md](docs/performance.md).
