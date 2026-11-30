# 9.2 Go client

[Contents](README.md) · Previous: [9.1 C client](09-clients-c.md) · Next: [9.3 Perl client](09-clients-perl.md)

The Go package `github.com/embark-systems/emfor/clients/go` gives a program the
address of a healthy backend of a service. The [emfor](01-what-emfor-is.md)
daemon on the same host checks the backends and writes the results to a local
store; a lookup only reads that store, so it sends nothing over the network.

This page describes emfor 0.8.1. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- Go 1.22 or later, with cgo: a C compiler and `pkg-config`.
- `libemfor` of the same release, on the build host and on every host that
  runs the program.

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

Then, in your module, the package at the same version:

```sh
$ go get github.com/embark-systems/emfor/clients/go@v0.8.1
```

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`main.go`:

```go
package main

import (
	"errors"
	"fmt"
	"os"

	emfor "github.com/embark-systems/emfor/clients/go"
)

func main() {
	service, key := "web.svc.emfor", "" // "" is no affinity key
	if len(os.Args) > 1 {
		service = os.Args[1]
	}
	if len(os.Args) > 2 {
		key = os.Args[2] // only for sticky services
	}

	addr, err := emfor.Lookup(service, key)
	var e *emfor.Error
	switch {
	case err == nil:
		fmt.Println(addr)
	case errors.As(err, &e) && e.Code == emfor.AllDown:
		fmt.Fprintln(os.Stderr, "no healthy backend:", e.Message)
		os.Exit(1)
	default:
		fmt.Fprintln(os.Stderr, err) // "NOT_FOUND: ..." and the like
		os.Exit(1)
	}
}
```

```console
$ go build -o app .
$ ./app
127.0.0.1:8080
$ ./app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ ./app db.svc.emfor
no healthy backend: service db.svc.emfor: no backend is healthy, and on_all_down is closed
```

`db.svc.emfor` is a service with `on_all_down = "closed"` whose backend is
down.

## Connect to the backend

The address goes to `net.Dial` as it is, IPv6 too. This program tries up to
three times:

```go
package main

import (
	"fmt"
	"net"
	"os"
	"time"

	emfor "github.com/embark-systems/emfor/clients/go"
)

// dial connects to a backend of service, trying up to three times.
func dial(service string) (net.Conn, error) {
	for attempt := 1; ; attempt++ {
		addr, err := emfor.Lookup(service, "")
		if err != nil {
			return nil, err // trying again would not help
		}
		conn, err := net.DialTimeout("tcp", addr, time.Second)
		if err == nil || attempt == 3 {
			return conn, err
		}
	}
}

func main() {
	service := "web.svc.emfor"
	if len(os.Args) > 1 {
		service = os.Args[1]
	}
	conn, err := dial(service)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer conn.Close()
	fmt.Println("connected to", conn.RemoteAddr())
}
```

```console
$ go build -o connect .
$ ./connect v6.svc.emfor
connected to [::1]:8081
```

## Reference

`emfor.Lookup(name, affinityKey string) (string, error)` returns `ip:port`, or
`[ip]:port` for IPv6. The affinity key matters only for sticky services; `""`
is no key.

A failed lookup is an `*emfor.Error` with `Code` and `Message`:

| `Code` | Shared name | Meaning |
| --- | --- | --- |
| `emfor.Unavailable` | `UNAVAILABLE` | The store cannot be used. |
| `emfor.Incompatible` | `INCOMPATIBLE` | The store's format or a record cannot be read. |
| `emfor.NotFound` | `NOT_FOUND` | No such service. |
| `emfor.AllDown` | `ALL_DOWN` | No backend may be chosen. |

[The errors](09-clients.md#the-errors) says what to do about each. A name or
key with a NUL byte, or one that is not valid UTF-8, gives a plain error, not
an `*emfor.Error`.

`Lookup` is safe from many goroutines. There is nothing to open or close.

## When it does not work

| Message | What to do |
| --- | --- |
| `build constraints exclude all Go files in .../emfor/clients/go@v0.8.1` | cgo is off. Build with `CGO_ENABLED=1` and a C compiler. A program that must be built without cgo can use [DNS](10-dns.md). |
| `Package emfor was not found in the pkg-config search path.` | Install `libemfor`, or set `PKG_CONFIG_PATH` to the directory of `emfor.pc`. |
| `error while loading shared libraries: libemfor.so.0.8: cannot open shared object file` | The host that runs the program needs `libemfor` too; run `ldconfig` after installing it. After an upgrade to another minor release the name changes: run `go get` for the new version and build again. |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set [`EMFOR_STORE`](09-clients.md#the-environment) to where its store is. |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put your user in the daemon's group and restart the program ([permissions](09-clients.md#permissions)). |
