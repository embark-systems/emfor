# 9.3 Perl client

[Contents](README.md) · Previous: [9.2 Go client](09-clients-go.md) · Next: [9.4 PHP client](09-clients-php.md)

The Perl module `Emfor` gives a program the address of a healthy backend of a
service. The [emfor](01-what-emfor-is.md) daemon on the same host checks the
backends and writes the results to a local store; a lookup only reads that
store, so it sends nothing over the network.

This page describes emfor 0.8.1. What all clients share (errors, environment,
permissions, threads and `fork`) is in
[chapter 9](09-clients.md#what-every-client-has-in-common).

## What you need

- A running emfor daemon of the same release on the same host
  ([chapter 4](04-installing.md)).
- `libemfor` of the same release.
- To build the module: Perl's headers (`libperl-dev` on Debian), a C compiler,
  `make` and `pkg-config`. Running it needs no CPAN modules.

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

Then the module:

```sh
$ cd ../perl
$ perl Makefile.PL && make -f Makefile.xs
# make -f Makefile.xs install
```

`Makefile.PL` writes `Makefile.xs`, so name that file: the `Makefile` in the
directory is the one that runs emfor's own tests. The build records where
`libemfor` is.

## Look up a backend

The services are [the ones of the examples](09-clients.md#the-services-in-the-examples).

`app.pl`:

```perl
use strict;
use warnings;
use Emfor;

my $service = $ARGV[0] // 'web.svc.emfor';
my $key     = $ARGV[1];    # only for sticky services

my $addr = eval { Emfor::lookup($service, $key) };
if (my $err = $@) {
    die $err unless ref $err;    # an invalid argument
    die "no healthy backend\n" if $err->code eq 'ALL_DOWN';
    die "$err\n";                # "NOT_FOUND: ..."
}
print "$addr\n";
```

```console
$ perl app.pl
127.0.0.1:8080
$ perl app.pl nope.svc.emfor
NOT_FOUND: no service named "nope.svc.emfor"
$ perl app.pl db.svc.emfor
no healthy backend
```

`db.svc.emfor` is a service with `on_all_down = "closed"` whose backend is
down.

## Connect to the backend

`IO::Socket::IP`, which comes with Perl, takes the address as it is. This
program tries up to three times:

```perl
use strict;
use warnings;
use Emfor;
use IO::Socket::IP;

# A socket connected to a backend of the service.
sub connect_service {
    my ($service) = @_;
    for (1 .. 3) {
        my $addr = Emfor::lookup($service);    # dies: trying again would not help
        my $sock = IO::Socket::IP->new(
            PeerAddr         => $addr,
            Timeout          => 1,
            GetAddrInfoFlags => 0,    # the default refuses IPv6 on some hosts
        );
        return $sock if $sock;
    }
    die "no backend of $service accepted the connection\n";
}

my $sock = eval { connect_service($ARGV[0] // 'web.svc.emfor') };
if (!$sock) {
    chomp(my $error = "$@");
    die "$error\n";
}
printf "connected to %s port %s\n", $sock->peerhost, $sock->peerport;
```

```console
$ perl connect.pl
connected to 127.0.0.1 port 8080
$ perl connect.pl v6.svc.emfor
connected to ::1 port 8081
```

Keep `GetAddrInfoFlags => 0`: without it, the connect to `[::1]:8081` failed in
the test container, which has no IPv6 address but loopback, with
`Address family for hostname not supported`.

## Reference

`Emfor::lookup($name, $affinity_key)` returns `ip:port`, or `[ip]:port` for
IPv6. The affinity key matters only for sticky services; `undef` or `""` is no
key.

A failed lookup dies with an `Emfor::Error` object: `code`, `message`, and
`"CODE: message"` when used as a string.

| `code` | Meaning |
| --- | --- |
| `UNAVAILABLE` | The store cannot be used. |
| `INCOMPATIBLE` | The store's format or a record cannot be read. |
| `NOT_FOUND` | No such service. |
| `ALL_DOWN` | No backend may be chosen. |

[The errors](09-clients.md#the-errors) says what to do about each. A NUL byte
in an argument dies with a plain string that starts
`Emfor::lookup: invalid argument`, so test `ref $@` before calling `code`.

Arguments are character strings, passed to the library as UTF-8. Decode bytes
first (`Encode::decode('UTF-8', $bytes)`), or a non-ASCII affinity key picks a
different backend than other languages do.

The module works in a child after `fork`. There is nothing to open or close.

## When it does not work

| Message | What to do |
| --- | --- |
| `pkg-config --variable=libdir emfor failed: install libemfor (clients/rust, cargo cinstall --features capi) first` | Install `libemfor`, or set `PKG_CONFIG_PATH` to the directory of `emfor.pc`, then run `perl Makefile.PL` again. |
| `UNAVAILABLE: store /var/lib/emfor/state.mdb does not exist; is the emfor daemon running?` | Start the daemon, or set [`EMFOR_STORE`](09-clients.md#the-environment) to where its store is. |
| `UNAVAILABLE: cannot open store /var/lib/emfor/state.mdb: Permission denied` | Put your user in the daemon's group and restart the program ([permissions](09-clients.md#permissions)). |

After an upgrade to another minor release of emfor, build and install the
module again.
