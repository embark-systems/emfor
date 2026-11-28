# Performance

A lookup reads the local state store: one LMDB read transaction, one JSON
record parsed, one backend picked. It sends nothing over the network. This
page gives measured figures for lookups and the limits behind them, and at
the end [the CPU the daemon spends on health
checks](#cpu-cost-of-health-checks).

## Measured figures

Measured on 2026-11-13 with `clients/rust/examples/bench.rs` (see
[Measuring lookups yourself](#measuring-lookups-yourself)) against a running
daemon:
the quick-start config of the [README](../README.md) with two healthy HTTP
backends, release build, Apple M4 Max (14 cores). Linux is Debian 13
(aarch64) in a container on the same machine. Figures vary by a few percent
from run to run.

| | macOS 27 | Linux 7.2 |
| --- | --- | --- |
| First lookup in a process (opens the store) | 443 µs | 151 µs |
| Lookup, one thread: median | 1.5 µs | 1.1 µs |
| Lookup, one thread: 99th percentile | 3.3 µs | 2.8 µs |
| DNS A query to the daemon on 127.0.0.1: median | 24.8 µs | 4.6 µs |

The Rust client is the library every other client wraps, so a C program
pays the same; Go, Python, Perl and PHP add their own call overhead on top.

Lookups from several threads of one process, in total:

| Threads | macOS 27 | Linux 7.2 |
| --- | --- | --- |
| 1 | 710,000 /s | 940,000 /s |
| 2 | 870,000 /s | 1,650,000 /s |
| 4 | 1,050,000 /s | 2,810,000 /s |
| 8 | 330,000 /s | 1,930,000 /s |
| 14 | 130,000 /s | 2,110,000 /s |

## Why throughput stops growing with threads

The client opens the store with `MDB_NOTLS`, and every lookup begins a new
read transaction. Beginning one takes the reader-table lock in the store's
lock file (`<store>-lock`), which every reader on the host shares. Beyond
about four threads that lock, not the lookup itself, sets the pace. On
Linux the total levels off at about two million lookups a second; macOS
locks degrade under contention, so there the total falls instead. macOS is
a development platform only.

A faster design was measured and not adopted: each thread keeps its read
transaction and renews it (`mdb_txn_reset` / `mdb_txn_renew`), and the
client's own locks become lock-free reads. With 8 threads that reached
5.2 million lookups a second on Linux and 3.6 million on macOS. The cost is
that every thread that has looked up keeps one LMDB reader slot until it
exits, where today a slot is held only during a lookup. The store has
1024 slots (`emfor_format::MAX_READERS`; LMDB's default is 126) for all
processes on the host, so a host with many worker processes or large thread
pools could run out and see lookups fail.

## Pinning threads to cores does not help

CPU affinity was tried on 2026-11-24 in the same Linux container
(14 vCPUs), with `taskset` around the bench program and the daemon running
unpinned. Three runs of each, in lookups a second in total:

| Threads | Not pinned | `taskset -c 0-3` | `taskset -c 0,2,4,6` |
| --- | --- | --- | --- |
| 4 | 3.1 to 3.5 million | 2.2 million | 2.0 to 3.1 million |
| 8 | 2.5 to 2.6 million | 2.0 to 3.3 million | 2.2 to 2.5 million |

With 4 threads pinning was slower; with 8 the runs differ more from each
other than the settings do. The one-thread median stayed at 0.92 to 0.96 µs
in every setting. The container's vCPUs are not a real socket or cache
layout, so this says nothing about a host with several sockets. The daemon
needs no pinning either: DNS answers come from memory, and checks wait for
the network. To keep emfor off some cores, use `CPUAffinity=` in a systemd
drop-in ([chapter 12](manual/12-operating.md#keeping-emfor-on-some-cpu-cores)).

## Measuring lookups yourself

With the daemon running, from the repository:

```sh
cargo build --release -p emfor-client --example bench
EMFOR_STORE=/var/lib/emfor/state.mdb \
  target/release/examples/bench web.svc.emfor --threads 8 --dns 127.0.0.1:5300
```

`--count N` sets the lookups per measurement (default 100000), `--threads T`
the threads of the throughput run (default 8), and `--dns ADDR` adds the DNS
comparison. The service must have a healthy backend, or the run stops at
the first error.

## CPU cost of health checks

The CPU the daemon uses grows with the number of checks a second and with
the work in each check. To estimate it:

- checks a second ≈ backends ÷ `interval` in seconds, counting the backends
  of every service (in a peer group this is an upper bound, because a member
  [checks the backends it is not assigned to less
  often](manual/11-peer-groups.md#how-the-votes-work); the CPU of the peer
  traffic was not measured)
- CPU, in % of one core ≈ 0.05 + checks a second × CPU per check in ms ÷ 10

| Check | CPU per check |
| --- | --- |
| `tcp` | about 0.2 ms |
| `http` | about 0.5 ms |
| `http` with `scheme = "https"` | about 1.6 to 1.9 ms |

Every `http` check opens a new connection, and with `https` makes a new TLS
handshake.

At 10 checks a second (20 backends at `interval = "2s"`) this comes to about
0.25 % of one core with `tcp`, 0.55 % with `http` and 1.7 to 2 % with
`https`. These are estimates: the figures behind them come from one backend,
and a daemon with many backends was not measured. The 0.05 % is a daemon that
runs next to no checks; among other things it writes its heartbeat to the
store every second. `exec` checks and check programs were not measured.

### What was measured

Measured on 2026-11-28: emfor 0.8.0, release build, FreeBSD 15.1-RELEASE-p6
(arm64) in a UTM virtual machine with 8 vCPUs on an Apple M4 Max.

- One backend, `interval = "200ms"` (about 5 checks a second),
  `timeout = "150ms"`, `rise = 1`, no peer group. The backend stayed healthy.
- The server was Python 3.12 `ThreadingHTTPServer` on the same machine.
  `https` used TLS 1.3 and a `ca_file` holding a private test CA.
- Counted: user and system CPU time of the emfor process only (`procstat -r`),
  over 150 seconds after 10 seconds of warm-up.
- Two rounds, with all seven daemons of a round running at the same time.

| Check | CPU in ms per second, two rounds | Per check, less the first row |
| --- | --- | --- |
| No checks (`interval = "1h"`) | 0.44, 0.50 | |
| `tcp` | 1.40, 1.48 | 0.19 ms |
| `http` | 2.94, 2.91 | 0.49 ms |
| `https`, ECDSA P-256, session tickets | 8.30, 9.05 | 1.6 ms |
| `https`, RSA 2048, session tickets | 9.07, 8.35 | 1.6 ms |
| `https`, ECDSA P-256, no tickets | 10.22, 10.05 | 1.9 ms |
| `https`, RSA 2048, no tickets | 8.95, 8.64 | 1.7 ms |

1 ms of CPU a second is 0.1 % of one core. With session tickets, a check
resumes the TLS session of an earlier one (confirmed for the ECDSA server:
455 of 456 connections). Full and resumed handshakes cost about the same, so
checking the certificate is not the main cost of `https`; where the rest goes
was not measured. Neither were the system's CA certificates in place of a
`ca_file`, or Linux.

### Longer intervals

A separate run on the same machine used one `tcp` backend that refused the
connection, for 180 seconds at each setting:

| `interval` | CPU in ms per second |
| --- | --- |
| `200ms` | 2.2 to 2.9 |
| `2s` | 0.61 |
| `7s` | 0.45 |
| `1h` | 0.40 |

A longer `interval` brings the daemon close to what it uses with no checks,
and it takes longer to notice a failure
([chapter 6](manual/06-health-checks.md#choosing-interval-timeout-rise-and-fall)).
Do not compare these figures with the table above: they come from another run,
with a backend that was down.

### Measuring the daemon's CPU

Take the CPU time of the process at two moments a few minutes apart: on
FreeBSD from `procstat -r <pid>`, on Linux from the `utime` and `stime` fields
(14 and 15) of `/proc/<pid>/stat`, which count clock ticks: divide by
`getconf CLK_TCK` (usually 100) to get seconds. The `WCPU` column of FreeBSD's
`top` is a decaying sample and moves around. Measure a release build: a debug
build uses much more CPU.
