# Building emfor and checking what it publishes

## Commands

The `emfor` executable takes a subcommand; `--config <path>` goes before or after it:

| Command | What it does |
| --- | --- |
| `emfor server` | Runs the daemon in the foreground until `SIGTERM` or `SIGINT`; `SIGHUP` reloads the config. |
| `emfor check-config [--show]` | Validates the config, starting and stopping any plugins it declares; prints `config ok: ...` and exits 0, or prints each error and exits 2. With `--show` it prints the merged config (the main file and its `include_dir` files) as TOML on standard output, each value followed by the file that set it, and the `config ok` lines go to standard error; defaults are not added and nothing is redacted. |
| `emfor status` | Shows what the running daemon publishes (see [emfor status](#emfor-status)). |
| `emfor lookup <service>` | Prints the backend a client library would give for a service (see [emfor lookup](#emfor-lookup)). |
| `emfor store-check [--path <path>]` | Checks the page structure of a store file offline, without changing it (see [The store and the disk](#the-store-and-the-disk)). |

`emfor` with no subcommand only prints this list and exits 2: it never starts a daemon. In 0.1.1 and earlier, `emfor` without a subcommand started the daemon and `--check-config` checked the config; `--check-config` now only prints `--check-config was replaced by "emfor check-config"` and exits 2.

## Building with an install prefix

The daemon looks for its config at `/etc/emfor/emfor.toml` unless `--config` says otherwise. To install under another prefix, set `EMFOR_PREFIX` when building; the default config path becomes `<prefix>/etc/emfor/emfor.toml`:

```sh
EMFOR_PREFIX=/usr/local cargo build --release --bin emfor
install -m 0755 target/release/emfor /usr/local/bin/emfor
```

| `EMFOR_PREFIX` | Default config path |
| --- | --- |
| not set | `/etc/emfor/emfor.toml` |
| `/usr` | `/etc/emfor/emfor.toml` |
| `/usr/local` | `/usr/local/etc/emfor/emfor.toml` |
| `/opt/emfor` | `/opt/emfor/etc/emfor/emfor.toml` |

- The prefix must be an absolute path; anything else fails the build.
- `cargo install --root <dir>` only decides where the binary goes. Cargo does not pass it to the build, so set `EMFOR_PREFIX` as well.

With `cargo install`, name each crate: the repository root is a workspace, not a package, so `cargo install --path .` fails with "found a virtual manifest". From an unpacked source release or a checkout:

```sh
EMFOR_PREFIX=/usr/local cargo install --locked --path crates/emfor-daemon --root /usr/local
cargo install --locked --path crates/emfor-check --root /usr/local
```

This installs `emfor` and `emfor-check` into `/usr/local/bin`; nothing else in the crates is installed. Packaging systems that run `cargo install` per crate (for example `CARGO_INSTALL_PATH` in FreeBSD ports) take the same two paths, `crates/emfor-daemon` and `crates/emfor-check`, with `EMFOR_PREFIX` set to the package prefix in the build environment; [packages/freebsd/](../../packages/freebsd/) is a copy of the FreeBSD port (`net-mgmt/emfor`) that does this.
- `emfor --help` shows the path that was built in, after `--config`.
- Only the config path changes. The store stays at the `[store] path` of the config (default `/var/lib/emfor/state.mdb`), and clients keep their own default; see the client READMEs.

## Running under systemd

[`examples/systemd/emfor.service`](../../examples/systemd/emfor.service) runs the daemon as user `emfor` with the binary at `/usr/local/bin/emfor` and the config at `/etc/emfor/emfor.toml`:

```sh
cargo build --release --bin emfor
install -m 0755 target/release/emfor /usr/local/bin/emfor
useradd --system --no-create-home --shell /usr/sbin/nologin emfor
install -m 0644 examples/systemd/emfor.service /etc/systemd/system/emfor.service
systemctl daemon-reload
systemctl enable --now emfor
```

`exec` checks and plugins get only `PATH`, `LANG`, `TZ` and `LC_*` of the daemon's environment. A value they need that the daemon does not have is set in the unit with `Environment=` or `EnvironmentFile=`, and the name goes in their `env_pass`: [the environment of programs emfor starts](../manual/06-health-checks.md#the-environment-of-check-programs).

Build without `EMFOR_PREFIX` (or with `/usr`) so that `emfor status` and `emfor check-config` find `/etc/emfor/emfor.toml` without `--config`; the unit passes `--config` itself.

The config can be split over a directory: `include_dir = "conf.d"` in the main file makes the daemon read every `*.toml` file there, in filename order, after the main file (a later file overrides an earlier one, tables merge key by key, lists are replaced). Create `/etc/emfor/conf.d` when installing, mode 0755 or stricter: the daemon refuses the config if the directory or a file in it is writable by group or others, or if the directory is missing. The main file is refused the same way from 0.7.0 (a mode that group or others can write, or an owner other than root or the daemon's user). `[store]` and `include_dir` stay in the main file. Rules, errors and `check-config` output: [chapter 3 of the manual](../manual/05-configuring.md#splitting-the-config-over-a-directory).

- **Store directory**: `StateDirectory=emfor` creates `/var/lib/emfor`, owned by `emfor` with mode 0755, for the default `[store] path`. Applications that use an emfor client need to reach it; `[store] file_mode` and `lock_file_mode` decide who can read the store. Do not switch to `DynamicUser=`: its directory sits under `/var/lib/private` (mode 0700), where clients cannot reach it. To keep the store on a tmpfs instead of the disk, mount one on `/var/lib/emfor` itself; see [keeping the store in memory](../manual/12-operating.md#keeping-the-store-in-memory).
- **Reload**: `systemctl reload emfor` runs `emfor check-config` first and fails without signalling the daemon if the config is invalid; otherwise it sends SIGHUP. `[store]`, `[dns] listen` and `[metrics] listen` changes need `systemctl restart emfor`.
- **Restarts**: the unit restarts the daemon after a crash, including exit status 70 (its state writer or a DNS listener stopped), but not after exit status 1 (a listen address in use, the store held by another emfor) or 2 (invalid config), which a retry does not fix. That holds for the daemon itself. `RestartPreventExitStatus` does not cover the `ExecStartPre` config check: with an invalid config, `systemctl restart emfor` stops the daemon and fails at once (the check exits with status 2), and systemd tries again every `RestartSec`. `StartLimitIntervalSec=60` and `StartLimitBurst=5` end that: after five starts in a minute the unit is `failed` ("Start request repeated too quickly"), about nine seconds in, and stays down. The same limit stops a daemon that crashes five times in a minute. The daemon is down for all of that time. Fix the config, then `systemctl reset-failed emfor` and `systemctl start emfor`. `systemctl reload` is the safe way to apply a change: it refuses an invalid config and leaves the running daemon alone.
- **Logs**: the daemon logs to stderr, which goes to the journal (`journalctl -u emfor`), without color escape sequences.
- **Hardening**: the file system is read-only except `/var/lib/emfor`, there is no access to home directories or devices, and no capabilities. `UMask=0027` makes files the daemon creates unreadable to others (the store files set their own mode, see `[store] file_mode`), and `ProtectProc=invisible` with `ProcSubset=pid` hide other users' processes and the non-process entries of `/proc`. Plugins run under the same limits. `MemoryDenyWriteExecute=yes` is left as a commented line in the unit: it works with emfor and `emfor-check dns`, but a plugin that generates code at run time would fail under it. A `[store] path` elsewhere needs `ReadWritePaths=<its directory>`; a plugin under a home directory needs `ProtectHome=` relaxed. For DNS on port 53, set `CapabilityBoundingSet=CAP_NET_BIND_SERVICE` and `AmbientCapabilities=CAP_NET_BIND_SERVICE`.

Checked with systemd 257 on Debian 13 (arm64), in a container running systemd as PID 1:

- `systemd-analyze verify` prints no warnings, and `systemd-analyze security` rates the unit 1.7 (OK) before `UMask=`, `ProtectProc=` and `ProcSubset=` were added; the unit with them was checked with systemd 252 on Debian 12 (arm64), where it rates 1.5 (OK, 1.7 for the old unit), the daemon starts, answers on DNS, a plugin (`emfor-check dns`) runs, `emfor lookup` works as an unprivileged user and `systemctl reload` works, with and without `MemoryDenyWriteExecute=yes`.
- Under the hardening, the daemon checks an HTTP backend and answers on DNS and `/metrics`; a second, unprivileged user reads the store with `emfor status`.
- `systemctl reload` applies a valid change; with an invalid config it fails and the daemon gets no SIGHUP (same PID, no `reload rejected` in its log).
- `systemctl restart` and `stop` work; after `kill -KILL` the daemon is restarted, and when the metrics port is taken it stops with status 1 and is not restarted.
- The invalid-config restart above was seen with systemd 252 on Rocky Linux 9.9 (arm64, a container running systemd as PID 1, the rpm of `packages/`): with an invalid `conf.d` file `systemctl restart` returned 1 at once, the unit was retried four times and was `failed` about nine seconds after the restart, and was still `failed` thirty seconds later. Without the two start-limit lines the same unit was retried 11 times in 22 seconds and never reached systemd's default limit (five starts in ten seconds, on the edge with `RestartSec=2s`); on Debian 12 it had reached it. A crash loop (`kill -KILL` right after each restart) ended at the fifth start: `failed`, result `signal`. After `reset-failed` and `start`, the daemon ran again, and a single `kill -KILL` was followed by a restart about two seconds later.
- The journal holds plain log lines: the daemon colors its log only when stderr is a terminal and `NO_COLOR` is not set.

## The store and the disk

The daemon commits to the store at least once a second (the heartbeat) and on every state change. By default (`[store] sync = false`) a commit does not wait for the disk (LMDB's `MDB_NOSYNC`): when the disk stalls, for example during an I/O burst, a RAID rebuild or a throttled cloud volume, a commit that waited could leave the heartbeat older than the clients' `max_staleness` (3 seconds by default), and every application on the host would treat every backend as unknown.

Nothing in the store needs to survive a crash of the host. The daemon rewrites every `svc/` record when it starts, and the applications that read the store stop with the host anyway. The one thing kept across restarts is the state history of `emfor status --history`.

A power loss can leave a store that was not flushed damaged. When the daemon starts and finds the store damaged (LMDB reports `MDB_CORRUPTED`, `MDB_PAGE_NOTFOUND` or `MDB_INVALID`), it logs a warning, moves the file to `<path>.corrupt` (replacing an older one), deletes `<path>-lock`, and starts with a new store; the state history is lost. `MDB_INVALID` is also what a file that is not an LMDB store gives, so a `[store] path` pointing at another file is moved aside, not deleted. A data file shorter than LMDB records it (its tail lost in the power loss) is damaged too: the warning says `truncated: <length> bytes, LMDB records <expected> bytes`. LMDB itself does not write pages it allocated and freed again within one commit, yet counts them, so the daemon extends the file with zero bytes to the recorded length after every commit; a store an older emfor left short that way cannot be told from a truncated one and is moved aside on the first start too, losing only the state history. Before it starts any thread, the daemon also checks an existing store, holding the writer lock for the check; when another daemon holds the lock, the store is not checked (it may be half way through a commit) and the start fails as before because the store is in use. First it reads the pages of the file that LMDB would reach (both trees of the file) and checks that each is what LMDB writes: its own page number, `lower` and `upper` in order, its nodes inside the page and one after another to its end, children and overflow pages inside the file. Then a child process opens the store, reads every key, and rewrites the keys on a copy of the file (`<path>.verify`, deleted afterwards; the store itself is not written). A page check that fails, damage that LMDB reports, a child that dies from a signal a damaged page causes (such as `SIGSEGV` or `SIGBUS`), or one that uses more than 10 seconds of CPU time (plus one second per 20 MiB of the file), makes the daemon move the store aside as above, and the warning says which. A child that is killed from outside (as by the kernel when memory runs out) or that waits for the disk for more than three times that limit says nothing about the file: the daemon keeps the store and logs `could not check state store`. A store that was replaced between the check and the start is kept as well. This covers only damage that is already in the file when the daemon starts; a page that is damaged while the daemon runs can still end it with `SIGSEGV` or `SIGBUS` (a test on 2026-12-06, Linux arm64, a release build, a 77-page store, one data page overwritten in the file while the daemon ran, 5 seconds each, `tools/store-damage-running.py`: a page of random bytes ended the daemon in 6 of 75 trials, a changed byte in a page header in 5 of 75, a page of zero bytes in none of 75; in a second run that started the daemon again on the same file, as systemd does, all 14 daemons that had ended came back on the first restart, the start check having moved the store aside), and a page whose old content looks valid cannot be told apart. The copy needs as much free space as the store; when it cannot be made, that part of the check is skipped. In a test on 2026-12-06 (Linux arm64, a release build, one data page damaged at a time, 3 seconds of run time each; `tools/docker-store-damage.sh`), without the check, on a 74-page store, a page of random bytes ended 22 of 72 starts with `SIGSEGV` or `SIGBUS`, a page of zero bytes 36 of 72, and a changed byte in a page header 13 of 72. With it, on a 77-page store, 75 pages of random bytes, 75 of zero bytes and 225 changed header bytes ended none; on a 143-page store of another shape (90 services of 5 backends) 141 of each ended none. Getting there took four versions of the check: each earlier one left one crash in 75 to 225 trials, the last of them a changed node pointer in a free-list page, which ends the daemon only when a commit takes pages from the free list and which no exercise of LMDB reproduced reliably. The same test on FreeBSD 15.1 (arm64, a release build, a 77-page store) ended none of 75 pages of random bytes, 75 of zero bytes and 225 changed header bytes, and moved all 19 stores damaged from a page to the end of the file aside; it was not run without the check there, so it shows no crash rate to compare. On macOS (Apple silicon, a release build, 16 KiB pages, a 32-page store) 30 pages of random bytes, 30 of zero bytes and 90 changed header bytes ended none, and all 8 stores damaged from a page to the end of the file were moved aside; the start took a median of 14 ms. Under systemd 252 on Rocky Linux 9.9 (arm64, SELinux enforcing, the shipped unit with `Restart=on-failure`), a store with one zeroed page that ended the old daemon at every start was restarted 5 times, each ending with `SIGSEGV`, until the unit was `failed`; with the check, the same store was moved aside at the first start and the unit stayed active with no restart and no SELinux denial. Not tested: other systems and what a real power loss leaves. The check makes the start slower by an amount that grows with the store: until the start was logged, a store of 4000 services of 2 backends (8000 backends, about 7 to 9 MB) took a median of 63 ms with the check and 34 ms without it, and a store of 40 services of 2 backends 11 to 13 ms against 3 ms (2026-12-22, 7 runs each, release builds, Docker on Apple silicon). An earlier version of this text said that the start was not measurably slower; those runs may have timed the same program twice (`tools/docker-store-damage.sh` could reuse an older build, fixed since). If the daemon dies the same way at every start, stop it and move the file away by hand (`mv <path> <path>.corrupt`, and delete `<path>-lock`): nothing in the store has to survive.

Never change the store in place (`cp` over it, `truncate`, `> state.mdb`): the daemon and every application read it through a memory map, and a file that becomes shorter while it is open ends each of them with `SIGBUS`. Write a replacement next to it and `mv` it over the path. Clients refuse a store that is already truncated when they open it (`UNAVAILABLE`, the message says `truncated`), and `emfor status` exits 2. To inspect a store file (or a moved-aside `<path>.corrupt`) offline without starting the daemon, run `emfor store-check --path <path>` (or `--config <config>`): it exits `0` when both meta pages and all reachable pages pass structural validation, `1` when structural damage is confirmed, and `2` for unrecognized files, missing/non-regular/unreadable targets, I/O errors, or concurrent changes.

Set `sync = true` to flush every commit before it completes, as emfor did before this setting existed. Commits run on a separate thread either way, so a slow disk does not hold up DNS answers, `/metrics` or the checks. Consider it on a host that can lose power or crash without a clean shutdown: LMDB documents that a store it flushes at every commit is not damaged by a crash of the host, while with `MDB_NOSYNC` it can be (see above, and what the daemon does with a damaged store). What it costs is the wait for the disk at each commit, and the stall described above; neither was measured here, and the claim about a flushed store is LMDB's, not something tested with emfor.

## Who can use the store

Applications read the store through the emfor client and register their reads in the lock file `<path>-lock`, so each application user needs to read the data file and write the lock file. `[store] file_mode` (default `0640`) and `lock_file_mode` (default `0660`) are the modes the daemon sets on them at every start, on files it creates and on files that already exist: only the daemon's user and its group can use the store, so the users of your applications have to be in the group of the daemon (`emfor` in the deb and rpm packages; with the FreeBSD port, the group of the daemon's user).

If `<path>-lock` is missing while the data file exists, the first client that opens the store creates it (mode `0644`, owned by that client's user), and the daemon may then fail to start because it cannot open a lock file that belongs to another user. Start the daemon before applications that run as another user, and do not delete the lock file alone ([chapter 9](../manual/09-clients.md#permissions)).

The lock file holds LMDB's reader table and the lock the daemon takes for each commit. Anyone who can write it can take the lock and stop the daemon's commits (the heartbeat stops and every client on the host sees a stale store), fill the reader table so lookups fail, or clear reader entries so that a lookup reads pages the daemon is rewriting. That is why the default keeps it to the daemon's group.

To let the users of your applications in, add each of them to the group of the daemon (for the deb and rpm packages: `usermod -aG emfor <user>`; they log in again, or the service restarts, to get the group) and make sure the existing files have that group (`chgrp emfor /var/lib/emfor/state.mdb /var/lib/emfor/state.mdb-lock`; the FreeBSD port keeps the store in `/var/db/emfor`). The daemon sets the mode of the store files and does not change their group. A file it creates takes the group of the store's directory on FreeBSD; on Linux it takes the group the daemon runs with, or the directory's group when the directory has the setgid bit. To use a group of your own instead of the daemon's:

1. Create a group, for example `emfor-clients`, and add each application user to it.
2. Make it the daemon's group. Under systemd, add `Group=emfor-clients` with `systemctl edit emfor`, and change `StateDirectoryMode=0755` to `0750` there; systemd then gives `/var/lib/emfor` that group. Under FreeBSD, `chgrp emfor-clients` and `chmod 0750` the store's directory (`/var/db/emfor` with the port): new files take the directory's group.
3. Existing store files keep their group: `chgrp emfor-clients /var/lib/emfor/state.mdb /var/lib/emfor/state.mdb-lock`, then restart the daemon.

To let every local user query the store instead, set `file_mode = "0644"` and `lock_file_mode = "0666"` in `[store]` and restart the daemon. That is the behavior before 0.7.0. Do it only on a host where every local user is trusted: `emfor check-config` and the daemon at start then warn, in one line for each option, about a mode that other users can write.

**Upgrading from 0.6 or earlier.** The defaults changed in 0.7.0 from `0644` and `0666` to `0640` and `0660`, and the daemon applies them to the existing files at its first start. An application whose user is not in the daemon's group then gets `UNAVAILABLE` from the client. Before the upgrade, add the application users to the group of the daemon, or write the two old values in `[store]`. The deb and rpm packages ship an `emfor.toml` without `[store]` keys, so they take the new defaults.

## emfor status

`emfor status` shows what the running daemon has published in the state store. It reads only the `[store]` table of the config (so it still works while the rest of the file has an error), opens the store read-only like a client, and never changes it. Like a client it needs read access to the store file and write access to the lock file (see [Who can use the store](#who-can-use-the-store)); with the lock file at mode 0444 it stops with `cannot open store … Permission denied`.

```console
$ emfor status
store: /var/lib/emfor/state.mdb
daemon: running, heartbeat 0.4s ago, up 3h12m, site tpe1, dns 127.0.0.1:5300, metrics 127.0.0.1:5301

api.svc.emfor  round-robin  on_all_down=open
  10.0.0.11:8080  healthy    0.8s ago  1.2ms
  10.0.0.12:8080  unhealthy  0.9s ago  -      connect: Connection refused

db.svc.emfor  failover  on_all_down=open  ALL DOWN
  10.0.3.1:5432   unhealthy  1.1s ago  -      auth: 28P01: password authentication failed for user "emfor"
```

- **daemon line**: `running` while the heartbeat is at most 3 seconds old; `stale` when it is older (the daemon hangs or is gone without a clean shutdown); `stopped` after a clean shutdown. A running daemon adds `dns` and its listen addresses when the config has a `[dns]` table, then `metrics` and its addresses when it has a `[metrics]` table, the addresses separated by spaces, as the daemon wrote them to `meta/dns_listen` and `meta/metrics_listen` at start (so a changed config that has not been applied by a restart does not show). The services shown are what the daemon last wrote; with a stale or stopped daemon, do not trust them.
- **service line**: the `balance`, `on_all_down`, and `ALL DOWN` when no backend is healthy.
- **backend lines**: health state after `rise` / `fall`, time since the last check finished (`never` before the first), the smoothed check latency (`-` when the backend is not healthy), then these markers, in this order, when they apply: `pool` for the fast backends of a `fastest` service, `backup` for a backup backend, `local-up` when a peer group votes the backend down while this host's own check passes, `voted` when this host is not an assigned checker of the backend (see [peer groups](../manual/11-peer-groups.md)), `FLAPPING (<n> changes in 10m)` for a flapping backend (see [State history](#state-history)), and `last check failed` for a backend that is still `healthy` but whose last check failed; then the message of the last failed check. A backend with `drain = true` shows `drained` in place of the state and, as the last marker after the others, `(checks: <state>)` with the state the checks give; it has no `last check failed` and no message, for example `127.0.0.1:9   drained    0.4s ago  -  (checks: unhealthy)`. In a peer group the `peers:` lines before the services say how many members are live, and end with `too few live members to vote` when the group cannot vote. The message is cleared by the next passing check, which can happen before the backend counts as healthy again (`rise`).

On a terminal the states are colored; set `NO_COLOR` to turn that off. Piped output has no escape sequences.

### Options

| Option | Effect |
| --- | --- |
| `--config <path>` | Config file to take `[store] path` from |
| `--service <name>` | Show one service |
| `--json` | One JSON object: `store`, `daemon` (`running`, `stale`, `stopped`), `heartbeat_ms`, `heartbeat_age_ms`, `started_at_ms`, `site`, `dns_listen` and `metrics_listen` (the `[dns]` and `[metrics]` listen addresses, or `null`), `services` (the store's service records as written), `history` (service name → its `hist/` value as written), `flapping` (`[{"service", "backend", "changes"}]`), `peers` (`meta/peers` as written, or `null`) and `assigned_checkers` (`[{"service", "backend", "checkers"}]` in rank order, or `null` while the daemon is not running or `meta/peers` is missing) |
| `--watch` | Redraw every second, scrolling with PgUp/PgDn, Up/Down and Home/End, until `q` or Ctrl-C; needs a terminal, not with `--json` |
| `--history` | List each backend's recorded state changes, newest first; not with `--json` or `--watch` |

### Exit status

| Status | When |
| --- | --- |
| 0 | The daemon is running and every shown service has a healthy backend |
| 1 | The daemon is stale or stopped, or a shown service is `ALL DOWN` |
| 2 | The config or store cannot be read, the store has another format version, or `--service` names no service |

A single unhealthy or flapping backend does not change the status: failing over is the daemon's job. This makes `emfor status` usable as a monitoring check as it is, for example from cron or a Nagios-style plugin; add `--service` to alert on one service only.

### Watching

`emfor status --watch` redraws every second. When a backend's state or failure message changes, or a service turns `ALL DOWN` or back, that row is shown in reverse video for one frame. Below the services it lists the last 10 changes, newest first: backend state changes from the stored [state history](#state-history), so changes from before `--watch` started are shown too, and daemon state changes it has seen since it started. Changes from an earlier day carry the date:

```
recent changes:
  14:03:12 api.svc.emfor 10.0.0.12:8080 healthy -> unhealthy
  14:01:40 daemon stopped -> running
  2026-11-12 23:50:00 api.svc.emfor 10.0.0.12:8080 unhealthy -> healthy
```

The `store:` and `daemon:` lines stay at the top. When the services and changes do not fit in the terminal, the last row shows which lines are on screen, for example `-- lines 1-21 of 60  PgUp/PgDn Up/Down Home/End  q quit --`, and the rest scrolls:

| Key | Scrolls |
| --- | --- |
| PgDn, Space / PgUp | One screen down / up |
| Down / Up | One line down / up |
| Home / End | To the first service / the last change |

The position is kept across refreshes. Lines wider than the terminal are cut at the right edge; use `--history` or `--json` for long failure reasons. `q` or Ctrl-C ends the watch; so do `SIGINT`, `SIGTERM` and `SIGHUP` (a closed ssh session). Each way, and also a crash, puts the terminal back as it was.

### State history

For each service the daemon keeps a `hist/<service>` key next to `svc/<service>`, holding the last 20 state changes of each backend that a check caused, written in the same transaction as the record. Resets to `unknown` (at start, or when `check` / `check_options` change on reload) are not recorded. The history survives restarts; at start and on reload the daemon drops the history of services and backends no longer in the config, and a value it cannot parse is logged as a warning and dropped. Clients and the DNS server do not read these keys. Each entry is about 90 bytes, so a service with 10 backends uses at most about 18 KB.

```console
$ emfor status --history --service api.svc.emfor
store: /var/lib/emfor/state.mdb
daemon: running, heartbeat 0.4s ago, up 3h12m, site tpe1

api.svc.emfor
  10.0.0.11:8080
    no changes recorded
  10.0.0.12:8080
    2026-11-13 14:03:12 healthy -> unhealthy  connect: Connection refused
    2026-11-13 14:02:50 unknown -> healthy
```

A backend with 5 or more changes between `healthy` and `unhealthy` in the last 10 minutes is flapping: `emfor status` marks its line with `FLAPPING (<n> changes in 10m)` and `--json` lists it under `flapping`. This is for display only; it changes neither the exit status nor what the daemon does.

## emfor lookup

`emfor lookup <service> [--key <k>] [--explain] [--json] [--dns A|AAAA]` prints the backend a client library would give for a service, and with `--explain` why: whether the store is stale, the tier the candidates come from, the reason every other backend is out, and how `balance` chooses. It reads the store at the `[store] path` of the config and applies `EMFOR_MAX_STALENESS`; it never writes the store. The command is part of `emfor`: nothing else is installed.

```console
$ emfor lookup api.svc.emfor
10.0.0.11:8080
```

Each run is a new process, so a rotating `balance` gives one of the candidates from a random start; use a `failover` service, or `sticky` with `--key`, for an answer that stays the same. `--json` prints one JSON object (fields only ever added), `--dns A|AAAA` explains what the DNS server of the daemon would answer, from the store (it can differ for about a second after a `reason` changes). Exit status: 0 an address (or, with `--dns`, candidates), 1 no backend can be chosen, 2 no such service, bad command line or unreadable config, 3 the store cannot be used. The details, with an example, are in [the manual](../manual/12-operating.md#emfor-lookup).

## Metrics

With a `[metrics]` table the daemon serves Prometheus metrics at `http://<listen>/metrics`. Without the table it opens no metrics socket.

```toml
[metrics]
listen = ["127.0.0.1:5301"]  # the default; several addresses allowed
```

At start the daemon logs `metrics on <addresses>`. If an address cannot be bound it exits with status 1 and names the address. Changing `listen` requires a restart: a reload with a different `listen` is rejected and the old config stays.

The server answers only `GET /metrics` (a query string is ignored): other paths get 404, other methods 405, and a malformed request or a request head over 8192 bytes 400. Right after start, until the daemon has set up its services, `GET /metrics` gets 503, so Prometheus records one failed scrape instead of a start time of 0 and no services. A client that has not sent its request within 5 seconds is disconnected; at most 16 connections are served at once. Every response closes the connection. The values come from the daemon's memory, the same state the DNS server answers from, not from the store.

### Metrics served

| Metric | Type | Labels | Value |
| --- | --- | --- | --- |
| `emfor_backend_state` | gauge | `service`, `backend`, `state` | 1 for the current state (`unknown`, `healthy`, `unhealthy`), 0 for the other two |
| `emfor_backend_check_latency_seconds` | gauge | `service`, `backend` | Smoothed check latency; only while the backend has one (healthy) |
| `emfor_backend_last_check_timestamp_seconds` | gauge | `service`, `backend` | Unix time the last check finished; after the first check |
| `emfor_backend_in_pool` | gauge | `service`, `backend` | 1 in the pool of a `fastest` service, else 0; other services have none |
| `emfor_backend_drain` | gauge | `service`, `backend` | 1 for a backend with `drain = true`, else 0; `emfor_backend_state` keeps the state the checks give |
| `emfor_service_all_down` | gauge | `service` | 1 when no backend is healthy |
| `emfor_backend_checks_total` | counter | `service`, `backend`, `result` | Checks by result: `up`, `down`, `error` |
| `emfor_backend_transitions_total` | counter | `service`, `backend`, `to` | State changes by new state: `unknown`, `healthy`, `unhealthy` |
| `emfor_build_info` | gauge | `version` | Always 1 |
| `emfor_start_time_seconds` | gauge | | Daemon start time, Unix seconds |
| `emfor_store_commit_failures_total` | counter | | Failed store commits since start |
| `emfor_clock_jumps_total` | counter | | Host clock jumps the daemon detected since start |
| `emfor_store_last_commit_timestamp_seconds` | gauge | | Unix time of the last successful store commit; after the first one. With a 1-second heartbeat, an age of more than a few seconds means commits are failing or stalled |
| `emfor_store_used_bytes` | gauge | | Bytes of the store in use; after the first commit |
| `emfor_store_map_size_bytes` | gauge | | `[store] map_size`; commits fail with `MDB_MAP_FULL` when `emfor_store_used_bytes` reaches it |
| `emfor_plugin_up` | gauge | `plugin` | 1 while the plugin runs and has answered the handshake, 0 while it is down or restarting; only with `[plugins]` |
| `emfor_plugin_restarts_total` | counter | `plugin` | Times the plugin was started again after it exited; from 0 when the plugin is started for a config |
| `emfor_dns_rate_limited_total` | counter | `action` | With `[dns]`: UDP answers over `rate_limit`, by what was sent instead: `truncated` or `dropped`; both from 0 |
| `emfor_peer_up` | gauge | `peer` | With `[peers]`: one per other member, 1 while a message from it was accepted in the last 3 seconds; a member removed on reload loses its series |
| `emfor_peer_messages_rejected_total` | counter | `reason` | With `[peers]`: dropped peer messages by the first check they failed: `malformed`, `auth` (wrong secret, or a message that does not decrypt), `sender`, `site`, `stale`, `replay`, `plaintext` (an unencrypted datagram while `accept_plaintext` is `false`); all seven from 0 |
| `emfor_peer_notifications_total` | counter | `direction` | With `[peers]`: backend failure reports `sent` (one per receiving member) and `received` (accepted, whether acted on or not) |
| `emfor_peer_results_total` | counter | `direction` | With `[peers]`: check results of assigned checkers `sent` (one per receiving member) and `received` (accepted, whether counted or not) |
| `emfor_peer_queue_dropped_total` | counter | | With `[peers]`: `down` and `result` messages not sent because the peer task fell more than 4096 messages behind (logged as `the peer task is behind`); should stay 0 |
| `emfor_peer_disagreements` | gauge | | With `[peers]`: backends the group votes down while this daemon's own check passes |
| `emfor_peer_checks_skipped_total` | counter | | With `[peers]`: check times this daemon did not check a backend because two of its assigned checkers agreed |

The two counters start at 0 when a backend first appears in the running daemon, keep counting across reloads (also when `check` or `check_options` change), and start again from 0 if the backend is removed and added back. They restart with the daemon; Prometheus handles that as a counter reset.

Services are listed by name and backends in config order. One service of 10 unreachable backends gives 118 series, that is 11 series per backend plus 8 for the daemon and the service (the test `series_for_ten_backends` in `crates/emfor-daemon/tests/metrics.rs` keeps it so). The size was measured at 11.6 KB per scrape for 107 series, before `emfor_backend_drain` added one series per backend; the 10 new lines add 740 bytes plus 147 bytes of `# HELP` and `# TYPE` (measured: 12.8 KB for 10 backends, 211 KB for 200 and 1.05 MB for 1000, about 1 KB per backend, with every 3rd or 4th backend drained and all of them unreachable, and with `[dns]` on, which adds the 2 `emfor_dns_rate_limited_total` series to the 118 of the test). A backend has no last-check series before its first check, a healthy backend adds the latency series, and a backend of a `fastest` service adds `in_pool`, so a backend has 10 to 13 series.

## Peer groups

The daemons of one site can pass backend failures on to each other and, with three or more members, vote on each backend (see docs/manual/11-peer-groups.md). To set one up:

1. Make a secret and put the same file on every host of the site:

   ```sh
   openssl rand -hex 32 > /etc/emfor/peers.key
   chown root:emfor /etc/emfor/peers.key   # the user the daemon runs as must read it
   chmod 640 /etc/emfor/peers.key
   ```

2. On every host set the top-level `site` and a `[peers]` table with the same `members` and that host's own `listen`:

   ```toml
   site = "dc1"

   [peers]
   listen = "10.0.0.5:5302"
   members = ["10.0.0.5:5302", "10.0.0.6:5302", "10.0.0.7:5302"]
   secret_file = "/etc/emfor/peers.key"
   ```

3. Allow UDP on port 5302 between the members, and keep their clocks in sync (NTP): messages more than 5 seconds off are dropped.
4. Restart each daemon (adding `[peers]` needs a restart). At start it logs `peer group on <listen> with <n> other members`, and `peer <address> is live` as the others come up. Hosts not yet configured just get no reports; nothing else changes for them.

Messages are encrypted with a key derived from the secret (`encrypt = true`, the default). Members running 0.3.0 cannot read them, so while some members still run 0.3.0, set `encrypt = false` on the upgraded ones (see [`[peers]`](../manual/11-peer-groups.md)). A daemon with `encrypt = true` drops plaintext messages by default (`accept_plaintext` follows `encrypt`; before 0.7.0 it defaulted to `true`), so while some member still sends plaintext, set `accept_plaintext = true` on the hosts that already encrypt, and remove it once every member sends encrypted messages.

With three or more live members, each backend has three assigned checkers (chosen per backend): they check it every `interval` and send their results to the others. The other members check it themselves at least every third `interval`, every 200 ms (up to `fall` checks) when their own check fails while the assigned checkers see it up, and every `interval` while fewer than two assigned checkers agree or while their own check fails, so a backend gets about `3 + (N − 3) ÷ 3` checks per `interval` from N members instead of N (see [Peer groups](../manual/03-concepts.md#peer-groups)). With fewer than three live members every member checks every backend every `interval`, and a member that sets `peers = false` on a service checks that service's backends itself every `interval` while the others choose the assigned checkers among the rest. The result messages go to every member, so each host sends and receives about `3 × backends ÷ interval` result messages a second (estimated: 1000 backends at a 2-second interval are about 1500 messages and 375 KB a second, whatever the group size). Peer groups are new in 0.3.0, and 0.2.0 refuses a config with `[peers]`, so every member of a group runs a version that votes.

To leave the group, remove `[peers]` and restart. To change the secret, replace the file on every host within a minute of each other. Each host reads the file every second; after its file changed it still signs with the previous secret for 60 seconds and accepts it for 120 seconds, so no message is dropped while the hosts change one by one.

### Scraping

```yaml
scrape_configs:
  - job_name: emfor
    scrape_interval: 15s
    static_configs:
      - targets: ["127.0.0.1:5301"]
```

The default address is loopback only, for a Prometheus or agent on the same host. To scrape from elsewhere, listen on an address the scraper can reach and allow only the scraper's address in the host firewall: the endpoint has no authentication and no TLS, and it shows every service name and backend address. To scrape over TLS with client certificates, keep `listen` on loopback and put a TLS proxy in front of it ([manual chapter 12](../manual/12-operating.md#metrics-over-tls)).

### Alerting rules

[`examples/prometheus/emfor-rules.yml`](../../examples/prometheus/emfor-rules.yml) has alerting rules for a scrape job named `emfor`:

| Alert | Fires when | Severity |
| --- | --- | --- |
| `EmforMetricsDown` | The endpoint cannot be scraped for 2 minutes | critical |
| `EmforServiceAllDown` | A service is `ALL DOWN` for 1 minute | critical |
| `EmforStoreCommitFailing` | A store commit failed in the last 5 minutes; clients soon see a stale heartbeat | critical |
| `EmforBackendUnhealthy` | A backend is unhealthy for 10 minutes, unless it is drained (`drain = true`, for maintenance: `unless on(instance, service, backend) emfor_backend_drain == 1`) | warning |
| `EmforBackendFlapping` | 5 or more changes between `healthy` and `unhealthy` in 10 minutes, like the `FLAPPING` mark of `emfor status` | warning |
| `EmforBackendCheckErrors` | More than half of a backend's checks in 10 minutes end in `error` (the check could not decide), for 10 minutes | warning |
| `EmforBackendNotChecked` | A backend's last check is over 5 minutes old, for 5 minutes | warning |

Draining every backend of a service makes it `ALL DOWN`: `emfor_service_all_down` is 1, `EmforServiceAllDown` fires, and `emfor status` exits 1. The other rules still count a drained backend by the state its checks give, so `EmforBackendFlapping` and `EmforBackendCheckErrors` can fire during maintenance. The durations are starting points; set them from the services' `interval`, `rise` and `fall`. `EmforBackendNotChecked` fires on services whose `interval` is close to 5 minutes, so raise its threshold if you have any. [`emfor-rules.test.yml`](../../examples/prometheus/emfor-rules.test.yml) next to it holds unit tests for the rules. After you change the rules, run both commands below; they were last checked with promtool 3.5.0:

```sh
promtool check rules examples/prometheus/emfor-rules.yml
promtool test rules examples/prometheus/emfor-rules.test.yml
```
