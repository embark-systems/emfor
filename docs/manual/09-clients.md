# 9. Client libraries

[Contents](README.md) · Previous: [8. How a backend is chosen](08-choosing-a-backend.md) · Next: [9.1 C client](09-clients-c.md)

A client library answers one question: "which `ip:port` should I connect to
for this service, right now?" It reads the local store, picks a backend as
[chapter 8](08-choosing-a-backend.md) describes, and returns. It sends
nothing over the network and does not retry, connect or pool connections:
that stays in your application.

Every client has one function, `lookup(service, affinity_key)`, and the same
four errors. This chapter describes what they share. Each language has a page
of its own with the installation steps, complete programs and the messages you
may meet:

| Language | `libemfor` | The wrapper |
| --- | --- | --- |
| [C](09-clients-c.md) | needed | none: `libemfor` is the C client |
| [Go](09-clients-go.md) | needed | `go get`, at the release's version |
| [Perl](09-clients-perl.md) | needed | built from the release's sources |
| [PHP](09-clients-php.md) 8.1 or later | needed | built from the release's sources |
| [Python](09-clients-python.md) 3.9 or later | needed | `pip install`, from the release's tag |
| [Rust](09-clients-rust.md) | not needed | a Cargo dependency on the release's tag |

The programs on those pages were built and run against an emfor 0.8.0 daemon
in a Debian 13 container on arm64, with `libemfor`, the daemon and the
wrappers made from the `v0.8.0` tag. They have not been run on macOS, FreeBSD
or amd64 for this manual.

## The services in the examples

To run the programs yourself, give the daemon these services (checked with
`emfor check-config` of 0.8.0) and start a TCP server on each backend's
address, for example `python3 -m http.server 8080 --bind 127.0.0.1`. Nothing
listens on port 5999, so `db.svc.emfor` is down. `v6.svc.emfor` has an IPv6
backend, and `cache.svc.emfor` is `sticky`: the same affinity key gets the same
backend.

```toml
# /etc/emfor/emfor.toml
[services."web.svc.emfor"]
check = "tcp"
backends = ["127.0.0.1:8080", "127.0.0.2:8080"]

[services."v6.svc.emfor"]
check = "tcp"
backends = ["[::1]:8081"]

[services."cache.svc.emfor"]
check = "tcp"
balance = "sticky"
backends = ["127.0.0.1:8080", "127.0.0.2:8080", "127.0.0.3:8080"]

[services."db.svc.emfor"]
check = "tcp"
on_all_down = "closed"
backends = ["127.0.0.1:5999"]
```

## What every client has in common

### The answer

`ip:port` for IPv4, `[ip]:port` for IPv6, ready to pass to a connect
function. The affinity key matters only for `balance = "sticky"`; no key and
an empty key are the same.

### The errors

| Code | Meaning | Example message |
| --- | --- | --- |
| `UNAVAILABLE` | The store cannot be used: missing, unreadable, another LMDB build (a client from another release), not initialized, or an invalid `EMFOR_MAX_STALENESS`. | `store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` |
| `INCOMPATIBLE` | The store's format version is neither 1 nor 2, or a record cannot be parsed. | |
| `NOT_FOUND` | No such service in the store. | `no service named "nope.svc.emfor"` |
| `ALL_DOWN` | No backend may be chosen and `on_all_down = "closed"` (or every backend is drained). | `service db.svc.emfor: no backend is healthy, and on_all_down is closed` |

Printed, an error reads `CODE: message`. What to do with each:

- `ALL_DOWN`: the service is down as far as emfor knows. Fail the request,
  or use a fallback.
- `NOT_FOUND`: usually a typo, or a service that is not in this host's
  config.
- `UNAVAILABLE`: the daemon is not running, the store is not readable by
  your user, or the client comes from another release. This is a problem of
  the host, not of the service.

A stale store is not an error: `on_all_down` decides
([chapter 8](08-choosing-a-backend.md#tiers)).

### Connecting and retrying

The lookup gives an address; connecting to it is your application's job.

- Look up again for every new connection. Do not keep the address.
- Set a connect timeout. A backend can fail between two health checks.
- When a connect fails, look up again and try a few times. `round-robin`
  usually gives another backend. `failover`, and `sticky` with the same key,
  give the same one until the health checks notice (about six seconds with the
  settings of the [quick start](02-quick-start.md)).
- A successful lookup does not promise a live backend: with
  `on_all_down = "open"` (the default) a service whose backends are all down
  still gets an answer.
- When the lookup itself fails, trying again at once does not help: handle the
  error as above.

### The environment

Read at the first lookup of a process, and again in a child after `fork`:

| Variable | Default | Meaning |
| --- | --- | --- |
| `EMFOR_STORE` | `/var/lib/emfor/state.mdb` | The store. Set it when `[store] path` is not the default (the FreeBSD port uses `/var/db/emfor/state.mdb`). |
| `EMFOR_MAX_STALENESS` | `3s` | How old the heartbeat may be: a positive whole number with `ms` or `s` (`1500ms`, `5s`). An invalid value makes every lookup fail: `UNAVAILABLE: EMFOR_MAX_STALENESS="3" is invalid: use a positive whole number followed by ms or s, such as 3s or 1500ms`. |
| `EMFOR_LIBRARY` | | Python only: the path of `libemfor`, when it is not in a standard directory. |

There is no other configuration. The client never reads the daemon's config.

### Permissions

The process needs read access to the store and **write access to its lock
file** (`<store>-lock`), where every reader registers. With the default
modes (0640 and 0660, owned by the daemon's user and group), put the
application's user in the daemon's group:

```sh
# usermod -aG emfor www-data
```

A user outside the group gets
`UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied`.
A process that is already running does not get a new group: restart the
application (or PHP-FPM) after `usermod`.
See [chapter 12](12-operating.md#who-can-read-the-store).

### Threads, fork and a replaced store

- `lookup` is safe from many threads at once. Round-robin counters are per
  process and start at a random backend.
- It works in a child after `fork()`, even if the parent looked up before or
  other threads were looking up at that moment: the child opens the store
  again.
- A lookup holds an LMDB reader slot only during the read. The store has
  1024 slots for the whole host. A process killed in the middle of a lookup
  leaves its slot taken until the daemon frees it, about once a minute.
- When the daemon replaces the store file (it moved a damaged one aside at
  start, or the file was deleted), running applications switch to the new
  file within about 100 ms. No restart is needed.
- A store file that exists but cannot be opened is tried again at most once
  a second; a missing one at every lookup, so an application started before
  the daemon finds the store as soon as it exists.

Do not delete `<store>-lock` alone, and start the daemon before applications
that run as root or as the daemon's user: if the lock file is missing, the
first process to open the store creates it, owned by that process's user, and
a daemon running as another user may then fail to start.

### Same release as the daemon

`libemfor` contains the daemon's own LMDB build, and the lock file format
depends on it: a system `liblmdb`, PHP's `dba` or a client of another emfor
release cannot read the store reliably. Install clients from the same
release as the daemon and upgrade them together. A mismatch shows up as
`UNAVAILABLE` with a message that says so.

### Cost

From [docs/performance.md](../performance.md) (Apple M4 Max, Rust client;
not measured for this manual):

| | macOS | Linux (container) |
| --- | --- | --- |
| First lookup in a process (opens the store) | 443 µs | 151 µs |
| Lookup, one thread, median | 1.5 µs | 1.1 µs |
| DNS A query to the daemon, median | 24.8 µs | 4.6 µs |

Go, Python, Perl and PHP add their own call overhead. Throughput grows with
threads up to about four; after that the shared reader lock of the store
sets the pace. A `sticky` lookup costs one MD5 per unit of weight of every
candidate. So: look up per request, not once at start-up. Caching the
answer defeats the health checks.

## Without a client library

- **DNS**: any program can resolve `web.svc.emfor` through the daemon's DNS
  server ([chapter 10](10-dns.md)). A and AAAA answers carry no port.
- **The command line**: `emfor lookup web.svc.emfor` prints one address and
  exits 0, or prints the error and exits 1 (`ALL_DOWN`), 2 (no such service)
  or 3 (store unusable). Fine for scripts; too slow to run per request.
