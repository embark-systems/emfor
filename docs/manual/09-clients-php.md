# 9.4 PHP client

[Contents](README.md) · Previous: [9.3 Perl client](09-clients-perl.md) · Next: [9.5 Python client](09-clients-python.md)

The PHP extension `emfor` gives a script the address of a healthy backend of a
service. The [emfor](01-what-emfor-is.md) daemon on the same host checks the
backends and writes the results to a local store; a lookup only reads that
store, so it sends nothing over the network.

This page describes emfor 0.8.0. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- `libemfor` of the same release.
- PHP 8.1 or later. To build the extension: PHP's development files
  (`php-dev` on Debian), a C compiler, `make` and `pkg-config`.

## Install

First `libemfor` (it needs Rust 1.85 or later,
[cargo-c](https://github.com/lu-zero/cargo-c) and a C compiler):

```sh
$ git clone --depth 1 --branch v0.8.0 https://github.com/embark-systems/emfor.git
$ cargo install cargo-c
$ cd emfor/clients/rust
# cargo cinstall --release --features capi --prefix /usr/local
# ldconfig
```

Then the extension. `phpize` writes its own Makefile, so build from a copy of
the sources:

```sh
$ mkdir -p /tmp/emfor-php
$ cp ../php/config.m4 ../php/emfor.c ../php/emfor_arginfo.h /tmp/emfor-php/
$ cd /tmp/emfor-php && phpize && ./configure --enable-emfor && make
# make install
```

Enable it with `extension=emfor` in an ini file PHP loads (`php --ini` lists
them). With Debian's PHP 8.4 packages:

```sh
# echo 'extension=emfor' > /etc/php/8.4/mods-available/emfor.ini
# phpenmod emfor
$ php -m | grep emfor
emfor
```

Build the extension for each PHP minor version you run, and restart PHP-FPM or
the web server after installing it.

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`app.php`:

```php
<?php
$service = $argv[1] ?? 'web.svc.emfor';
$key = $argv[2] ?? null;    // only for sticky services

try {
    $addr = Emfor\lookup($service, $key);
} catch (Emfor\LookupException $e) {
    fwrite(STDERR, $e->getMessage() . "\n");   // "NOT_FOUND: ..." and the like
    exit(1);
}
echo $addr, "\n";
```

```console
$ php app.php
127.0.0.1:8080
$ php app.php nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
```

## Connect to the backend

The address goes into a `tcp://` URL as it is, IPv6 too. This script tries up
to three times:

```php
<?php
/** A stream connected to a backend of the service. */
function connect_service(string $service)
{
    for ($attempt = 1; $attempt <= 3; $attempt++) {
        $addr = Emfor\lookup($service);    // throws: trying again would not help
        $conn = @stream_socket_client("tcp://$addr", $errno, $error, 1.0);
        if ($conn !== false) {
            return $conn;
        }
    }
    throw new RuntimeException("no backend of $service accepted the connection: $error");
}

try {
    $conn = connect_service($argv[1] ?? 'web.svc.emfor');
} catch (RuntimeException $e) {    // LookupException is one
    fwrite(STDERR, $e->getMessage() . "\n");
    exit(1);
}
echo 'connected to ', stream_socket_get_name($conn, true), "\n";
```

```console
$ php connect.php v6.svc.emfor
connected to [::1]:8081
```

`v6.svc.emfor` is a service with an IPv6 backend.

## Under PHP-FPM

Every worker process is a client of its own. Two things differ from the command
line:

- **The group.** The pool's user needs to be in the daemon's group
  (`usermod -aG emfor www-data`), and PHP-FPM must be restarted afterwards.
- **The environment.** PHP-FPM clears the environment of its workers
  (`clear_env`, on by default), so an `EMFOR_STORE` set for the service does
  not reach them. Set it in the pool's configuration:

  ```ini
  env[EMFOR_STORE] = /var/db/emfor/state.mdb
  ```

  Only a store that is not at `/var/lib/emfor/state.mdb` needs this. The same
  holds for `EMFOR_MAX_STALENESS`.

## Reference

`Emfor\lookup(string $name, ?string $affinity_key = null): string` returns
`ip:port`, or `[ip]:port` for IPv6. The affinity key matters only for sticky
services; `null` or `""` is no key.

A failed lookup throws `Emfor\LookupException`, which is a
`RuntimeException`:

| `$e->errorCode` | `getCode()` | Meaning |
| --- | --- | --- |
| `UNAVAILABLE` | 1 | The store cannot be used. |
| `INCOMPATIBLE` | 2 | The store's format or a record cannot be read. |
| `NOT_FOUND` | 3 | No such service. |
| `ALL_DOWN` | 4 | No backend may be chosen. |

`getMessage()` is `"CODE: message"`.
[The errors](09-clients.md#the-errors) says what to do about each. A NUL byte
or invalid UTF-8 in an argument throws `ValueError`.

The extension works after `pcntl_fork()` and next to the `dba` extension's
`lmdb` handler.

## When it does not work

| Message | What to do |
| --- | --- |
| `Call to undefined function Emfor\lookup()` | The extension is not loaded in this PHP: the command line, PHP-FPM and the web server each read their own ini files. Restart the service after enabling it. |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set `EMFOR_STORE` (under PHP-FPM, in the pool). |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put the user PHP runs as in the daemon's group and restart it ([permissions](09-clients.md#permissions)). |

After an upgrade to another minor release of emfor, build and install the
extension again.
