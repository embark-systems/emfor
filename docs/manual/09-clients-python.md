# 9.5 Python client

[Contents](README.md) · Previous: [9.4 PHP client](09-clients-php.md) · Next: [9.6 Rust client](09-clients-rust.md)

The Python package `emfor` gives a program the address of a healthy backend of
a service. The [emfor](01-what-emfor-is.md) daemon on the same host checks the
backends and writes the results to a local store; a lookup only reads that
store, so it sends nothing over the network.

This page describes emfor 0.8.1. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- `libemfor` of the same release.
- Python 3.9 or later. The package uses `ctypes`: nothing in it is compiled.

## Install

First `libemfor` (it needs Rust 1.85 or later,
[cargo-c](https://github.com/lu-zero/cargo-c) and a C compiler):

```sh
$ git clone --depth 1 --branch v0.8.1 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

Then the package, here into a virtual environment, straight from the release's
tag (this needs `git`, and `python3-venv` on Debian):

```sh
$ python3 -m venv .venv
$ .venv/bin/pip install "git+https://github.com/embark-systems/emfor@v0.8.1#subdirectory=clients/python"
```

From the checkout above, `pip install` of its `clients/python` directory does
the same. Debian's system `pip` refuses to install outside a virtual
environment (`externally-managed-environment`).

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`app.py`:

```python
import sys
import emfor

service = sys.argv[1] if len(sys.argv) > 1 else "web.svc.emfor"
key = sys.argv[2] if len(sys.argv) > 2 else None  # only for sticky services

try:
    addr = emfor.lookup(service, affinity_key=key)
except emfor.AllDownError as e:
    sys.exit(f"no healthy backend: {e.message}")
except emfor.Error as e:
    sys.exit(f"{e.code}: {e.message}")
print(addr)
```

```console
$ .venv/bin/python app.py
127.0.0.1:8080
$ .venv/bin/python app.py nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ .venv/bin/python app.py db.svc.emfor
no healthy backend: service db.svc.emfor: no backend is healthy, and on_all_down is closed
```

`db.svc.emfor` is a service with `on_all_down = "closed"` whose backend is
down.

## Connect to the backend

`socket.create_connection` wants the host and the port apart, and an IPv6
address without its brackets. `connect.py` does that and tries up to three
times:

```python
import socket
import sys
import emfor


def connect(service, attempts=3, timeout=1.0):
    """A socket connected to a backend of the service."""
    for attempt in range(1, attempts + 1):
        addr = emfor.lookup(service)  # emfor.Error: trying again would not help
        host, _, port = addr.rpartition(":")
        try:
            return socket.create_connection((host.strip("[]"), int(port)), timeout)
        except OSError:
            if attempt == attempts:
                raise


service = sys.argv[1] if len(sys.argv) > 1 else "web.svc.emfor"
try:
    with connect(service) as sock:
        print("connected to", sock.getpeername())
except (emfor.Error, OSError) as e:
    sys.exit(str(e))
```

```console
$ .venv/bin/python connect.py
connected to ('127.0.0.1', 8080)
$ .venv/bin/python connect.py v6.svc.emfor
connected to ('::1', 8081, 0, 0)
```

`v6.svc.emfor` is a service with an IPv6 backend. The socket keeps the
timeout: call `settimeout` if reading may take longer.

## Reference

`emfor.lookup(name, affinity_key=None)` returns `"ip:port"`, or `"[ip]:port"`
for IPv6. The affinity key matters only for sticky services; `None` or `""` is
no key.

A failed lookup raises a subclass of `emfor.Error`, with `.code` and
`.message`; `str(e)` is `"CODE: message"`:

| Exception | `.code` | Meaning |
| --- | --- | --- |
| `emfor.UnavailableError` | `UNAVAILABLE` | The store cannot be used. |
| `emfor.IncompatibleError` | `INCOMPATIBLE` | The store's format or a record cannot be read. |
| `emfor.NotFoundError` | `NOT_FOUND` | No such service. |
| `emfor.AllDownError` | `ALL_DOWN` | No backend may be chosen. |

[The errors](09-clients.md#the-errors) says what to do about each. An argument
that is not `str` raises `TypeError`; one with a NUL character raises
`ValueError`.

`lookup` is safe from many threads (the GIL is released during the call) and
after `os.fork()`. There is nothing to open or close.

The package loads `libemfor` when it is imported: from the path in
`EMFOR_LIBRARY` if that is set, otherwise by name from the places the system
searches. Set the variable for a library outside the standard directories.

## When it does not work

| Message | What to do |
| --- | --- |
| `ImportError: cannot find libemfor (tried libemfor.so.0.8, ...)` | Install `libemfor` and run `ldconfig`, or set `EMFOR_LIBRARY` to the library's path. |
| `ImportError: cannot load libemfor from EMFOR_LIBRARY=...` | The variable names a file that is missing or is not the library. |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set [`EMFOR_STORE`](09-clients.md#the-environment) to where its store is. |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put your user in the daemon's group and restart the program ([permissions](09-clients.md#permissions)). |

When you upgrade emfor, upgrade `libemfor` and this package together.
