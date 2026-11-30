# 9.6 Rust client

[Contents](README.md) · Previous: [9.5 Python client](09-clients-python.md) · Next: [10. DNS](10-dns.md)

The crate `emfor-client` gives a Rust program the address of a healthy backend
of a service. The [emfor](01-what-emfor-is.md) daemon on the same host checks
the backends and writes the results to a local store; a lookup only reads that
store, so it sends nothing over the network.

This page describes emfor 0.8.1. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- Rust 1.85 or later, and a C compiler: the crate builds LMDB into your
  program. No `libemfor` and no cargo-c.

## Install

Depend on the release's tag:

```text
# Cargo.toml of your application
[dependencies]
emfor-client = { git = "https://github.com/embark-systems/emfor", tag = "v0.8.1" }
```

A path to a checkout of the same tag works too:
`emfor-client = { path = "emfor/clients/rust" }`.

Your application's `Cargo.lock` chooses the version of `lmdb-master-sys`, the
crate that holds LMDB. The client and the daemon must have the same LMDB, so
keep it at the daemon's version, which is 0.2.6 for emfor 0.8.1:

```sh
$ cargo update -p lmdb-master-sys --precise 0.2.6
```

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`src/main.rs`:

```rust
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let service = args.next().unwrap_or_else(|| "web.svc.emfor".into());
    let key = args.next(); // only for sticky services

    match emfor_client::lookup(&service, key.as_deref()) {
        Ok(addr) => {
            println!("{addr}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}"); // "NOT_FOUND: ..." and the like
            ExitCode::FAILURE
        }
    }
}
```

The package is called `app` here:

```console
$ cargo build --release
$ ./target/release/app
127.0.0.1:8080
$ ./target/release/app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## Connect to the backend

The address parses as a `SocketAddr`, IPv6 too. `src/bin/connect.rs` tries up
to three times:

```rust
use std::error::Error;
use std::net::{SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

/// A stream connected to a backend of the service, trying up to three times.
fn connect(service: &str) -> Result<TcpStream, Box<dyn Error>> {
    let mut attempt = 1;
    loop {
        // A failed lookup returns at once: trying again would not help.
        let addr: SocketAddr = emfor_client::lookup(service, None)?.parse()?;
        match TcpStream::connect_timeout(&addr, Duration::from_secs(1)) {
            Ok(stream) => return Ok(stream),
            Err(e) if attempt == 3 => return Err(e.into()),
            Err(_) => attempt += 1,
        }
    }
}

fn main() -> ExitCode {
    let service = std::env::args().nth(1).unwrap_or_else(|| "web.svc.emfor".into());
    match connect(&service).and_then(|s| Ok(s.peer_addr()?)) {
        Ok(peer) => {
            println!("connected to {peer}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
```

```console
$ ./target/release/connect v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` is a service with an IPv6 backend. A lookup takes
microseconds ([cost](09-clients.md#cost); the first one in a process opens the
store and takes longer), so an async program can call it directly.

## Reference

`emfor_client::lookup(name: &str, affinity_key: Option<&str>) -> Result<String, Error>`
returns `ip:port`, or `[ip]:port` for IPv6. The affinity key matters only for
sticky services; `None` and `Some("")` are no key.

`Error` has the fields `code` and `message`, implements `std::error::Error`,
and displays as `CODE: message`:

| `ErrorCode` | `as_str()` | Meaning |
| --- | --- | --- |
| `Unavailable` | `UNAVAILABLE` | The store cannot be used. |
| `Incompatible` | `INCOMPATIBLE` | The store's format or a record cannot be read. |
| `NotFound` | `NOT_FOUND` | No such service. |
| `AllDown` | `ALL_DOWN` | No backend may be chosen. |

[The errors](09-clients.md#the-errors) says what to do about each.

`lookup` is safe from many threads and in a child after `fork`. There is
nothing to open or close. The `testing` and `daemon-internal` features of the
crate are not public API.

## When it does not work

| Message | What to do |
| --- | --- |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set [`EMFOR_STORE`](09-clients.md#the-environment) to where its store is. |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put your user in the daemon's group and restart the program ([permissions](09-clients.md#permissions)). |

When you upgrade emfor, change the tag, run the `cargo update` above with the
new release's version of `lmdb-master-sys` (it is in the release's
`Cargo.lock`), and build again.
