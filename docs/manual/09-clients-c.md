# 9.1 C client

[Contents](README.md) · Previous: [9. Client libraries](09-clients.md) · Next: [9.2 Go client](09-clients-go.md)

`libemfor` gives a C program the address of a healthy backend of a service.
The [emfor](01-what-emfor-is.md) daemon on the same host checks the backends
and writes the results to a local store; a lookup only reads that store, so it
sends nothing over the network.

This page describes emfor 0.8.1. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- To build `libemfor`: Rust 1.85 or later, a C compiler and
  [cargo-c](https://github.com/lu-zero/cargo-c).
- To build your program: a C compiler and `pkg-config`.

## Install

```sh
$ git clone --depth 1 --branch v0.8.1 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

This installs the shared library `libemfor.so` (soname `libemfor.so.0.8`), the
static library `libemfor.a`, the header `emfor.h` and `emfor.pc` for
`pkg-config`. `ldconfig` is for Linux; it makes the dynamic linker find the new
library.

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`app.c`:

```c
#include <emfor.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    const char *service = argc > 1 ? argv[1] : "web.svc.emfor";
    const char *key = argc > 2 ? argv[2] : NULL; /* only for sticky services */
    char addr[EMFOR_ADDR_MAX];

    emfor_status st = emfor_lookup(service, key, addr, sizeof addr);
    if (st != EMFOR_OK) {
        fprintf(stderr, "%s: %s\n", emfor_status_name(st), emfor_last_error());
        return 1;
    }
    printf("%s\n", addr);
    return 0;
}
```

```console
$ cc app.c $(pkg-config --cflags --libs emfor) -o app
$ ./app
127.0.0.1:8080
$ ./app nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## Connect to the backend

The address is `ip:port`, or `[ip]:port` for IPv6, so a C program splits it
before `getaddrinfo`. `connect.c` tries up to three times:

```c
#include <emfor.h>
#include <netdb.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* Connect to "ip:port" or "[ip]:port". Returns a socket, or -1. */
static int dial_addr(const char *addr)
{
    char host[EMFOR_ADDR_MAX];
    snprintf(host, sizeof host, "%s", addr);
    char *colon = strrchr(host, ':');
    if (colon == NULL)
        return -1;
    *colon = '\0';
    char *ip = host;
    if (ip[0] == '[') { /* IPv6: drop the brackets */
        ip++;
        colon[-1] = '\0';
    }
    struct addrinfo hints = {.ai_socktype = SOCK_STREAM,
                             .ai_flags = AI_NUMERICHOST | AI_NUMERICSERV};
    struct addrinfo *ai;
    if (getaddrinfo(ip, colon + 1, &hints, &ai) != 0)
        return -1;
    int fd = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
    if (fd >= 0 && connect(fd, ai->ai_addr, ai->ai_addrlen) != 0) {
        close(fd);
        fd = -1;
    }
    freeaddrinfo(ai);
    return fd;
}

int main(int argc, char **argv)
{
    const char *service = argc > 1 ? argv[1] : "web.svc.emfor";

    for (int attempt = 0; attempt < 3; attempt++) {
        char addr[EMFOR_ADDR_MAX];
        emfor_status st = emfor_lookup(service, NULL, addr, sizeof addr);
        if (st != EMFOR_OK) { /* trying again would not help */
            fprintf(stderr, "%s: %s\n", emfor_status_name(st), emfor_last_error());
            return 1;
        }
        int fd = dial_addr(addr);
        if (fd >= 0) {
            printf("connected to %s\n", addr);
            close(fd);
            return 0;
        }
    }
    fprintf(stderr, "no backend of %s accepted the connection\n", service);
    return 1;
}
```

```console
$ cc connect.c $(pkg-config --cflags --libs emfor) -o connect
$ ./connect
connected to 127.0.0.1:8080
$ ./connect v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` is a service with an IPv6 backend. The example leaves the
connect timeout to the system, which can be minutes for a host that does not
answer: give your program a timeout of its own (a non-blocking `connect` and
`poll`).

## Reference

| Function | |
| --- | --- |
| `emfor_status emfor_lookup(const char *name, const char *affinity_key, char *out, uintptr_t out_len)` | Writes the address and a NUL to `out`. `affinity_key` may be `NULL`. On failure `out` is unchanged. |
| `const char *emfor_status_name(int status)` | `"OK"`, `"ALL_DOWN"` and so on; static. |
| `const char *emfor_last_error(void)` | Why this thread's last `emfor_lookup` failed; empty when it succeeded. Valid until the thread's next emfor call. |

| Status | Value | Meaning |
| --- | --- | --- |
| `EMFOR_OK` | 0 | The address is in `out`. |
| `EMFOR_UNAVAILABLE` | 1 | The store cannot be used. |
| `EMFOR_INCOMPATIBLE` | 2 | The store's format or a record cannot be read. |
| `EMFOR_NOT_FOUND` | 3 | No such service. |
| `EMFOR_ALL_DOWN` | 4 | No backend may be chosen. |
| `EMFOR_INVALID_ARGUMENT` | 5 | A `NULL` name or buffer, a string that is not UTF-8, or a buffer that is too small. C only. |

[The errors](09-clients.md#the-errors) says what to do about each.
`EMFOR_ADDR_MAX` (64) is a buffer size that always fits. The header also
defines `EMFOR_MAJOR`, `EMFOR_MINOR` and `EMFOR_PATCH`.

There is nothing to open or close: the library opens the store at the first
lookup. `emfor_lookup` is safe from many threads and in a child after `fork`.

Link the shared library when you can. It exports only the `emfor_*` functions,
so its LMDB cannot clash with another one in the same process; the static
library carries LMDB's `mdb_*` symbols as they are.

## When it does not work

| Message | What to do |
| --- | --- |
| `Package emfor was not found in the pkg-config search path.` | `libemfor` is not installed, or its `emfor.pc` is in a directory `pkg-config` does not search: set `PKG_CONFIG_PATH`. |
| `error while loading shared libraries: libemfor.so.0.8: cannot open shared object file` | Run `ldconfig`. For a library outside the standard directories, link with `-Wl,-rpath,<libdir>`. After an upgrade to another minor release the name changes: build your program again. |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set [`EMFOR_STORE`](09-clients.md#the-environment) to where its store is. |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put your user in the daemon's group and restart the program ([permissions](09-clients.md#permissions)). |
