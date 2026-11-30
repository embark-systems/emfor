# Packages

Packaging of emfor for the systems it is deployed on.

| Directory | What |
| --- | --- |
| [`freebsd/`](freebsd/) | A copy of the FreeBSD port `net-mgmt/emfor`, which is in the ports tree; see its [README](freebsd/README.md). |
| `deb/`, `rpm/`, `common/` | The `emfor` deb and rpm: the maintainer scripts of each, and the files they share (the systemd unit, the packaged config, the `conf.d` README). Their metadata (name, assets, dependencies) is in `[package.metadata.deb]` and `[package.metadata.generate-rpm]` of [`crates/emfor-daemon/Cargo.toml`](../crates/emfor-daemon/Cargo.toml). |
| `libemfor.sh`, `rpm/libemfor.spec` | The packages of `libemfor`, the C client library ([below](#the-libemfor-packages)). |
| `Dockerfile`, `build.sh` | The builder image and the script that builds all the packages into `dist/`. |
| `dist/` | The built `.deb` and `.rpm`. Build output: do not commit it. |
| `notices/` | The license notices that go into both, written by `tools/third-party-notices.py`. Build output: do not commit it. |

## Building the deb and rpm

```sh
packages/build.sh                        # for this machine's architecture
PLATFORM=linux/amd64 packages/build.sh   # for another one (slow if emulated)
```

It builds the image `emfor-packages` (Debian 11 with Rust, `cargo-deb`,
`cargo-generate-rpm`, `cargo-c` and `rpm`; again when an image of that name
lacks one of the tools), builds `emfor` and `emfor-check` in release mode with
`--locked`, and writes `dist/emfor_<version>-1_<arch>.deb` and
`dist/emfor-<version>-1.<arch>.rpm`. The build container has glibc 2.31, so
the binaries run on Debian 11 and later, Ubuntu 20.04 and later, and RHEL 9
and its relatives (glibc 2.34). The version is the one in `Cargo.toml`.
It then builds [the `libemfor` packages](#the-libemfor-packages). The
packages that `build.sh` writes are not signed.

Before it makes the packages, `build.sh` runs
[`tools/third-party-notices.py`](../tools/third-party-notices.py), which writes
`notices/THIRD-PARTY` (the crates linked into the two programs for this
architecture, with the license and notice files they publish, those of the C
code they bundle among them, such as LMDB and AWS-LC) and
`notices/COPYRIGHT-rust-std.html` (the toolchain's notices for the Rust
standard library). The script stops the build when a crate publishes no license
file and the script does not name it, or when a file it expects in a bundled
library has moved: after a dependency update that does that, look at the crate
and change the lists at the top of the script. To run `cargo deb` or `cargo
generate-rpm` by hand, run the script first. A package that leaves the standard
library's notices to the toolchain's own package (the FreeBSD port) runs it
with `--no-rust-std`, which writes `THIRD-PARTY` alone and leaves the standard
library out of it.

## The libemfor packages

[`libemfor.sh`](libemfor.sh), which `build.sh` runs in its container, builds
`libemfor` with cargo-c and writes to `dist/`:

| deb | rpm | Holds |
| --- | --- | --- |
| `libemfor<soname version>_<version>-1_<arch>.deb` | `libemfor-<version>-1.<arch>.rpm` | The shared library (`libemfor.so.<soname version>`) and its license notices. |
| `libemfor-dev_<version>-1_<arch>.deb` | `libemfor-devel-<version>-1.<arch>.rpm` | `emfor.h`, `libemfor.so` and `emfor.pc`, to build against the library. Needs the runtime package of the same version. |

The soname version is `0.Y` for the releases `0.Y.Z`. It is part of the deb's
name, so the libraries of two minor releases can be installed side by side; the
rpm is named `libemfor` for all of them, so an upgrade to a new minor release
removes the old library, and programs built against it have to be built again
first. The static library is not packaged: it carries the symbols of the
bundled LMDB. Neither package depends on `emfor`: install the daemon and the
library from the same release.

[`tools/libemfor-package-test.sh`](../tools/libemfor-package-test.sh) tests the
four packages in Debian 11 and Rocky Linux 9 containers.

## Signing

`tools/sign-packages.sh sign` signs the packages of `packages/dist/` with the
key in `SIGN_KEY` (a fingerprint), and `tools/sign-packages.sh verify` checks
the result in clean containers that hold only the public key. An rpm gets
its signature inside the file (`rpmsign --addsign`; it needs a Linux host or
container). A deb gets a detached `NAME.deb.asc`: apt verifies a repository,
not a single file. Both go into `SHA256SUMS`, which is signed as
`SHA256SUMS.asc`, and the public key is written as `emfor-release.asc` and
`emfor-release.gpg`. A user checks with `rpm --import emfor-release.asc` and
`rpm -K emfor-*.rpm`, and with `gpg --import emfor-release.asc`,
`gpg --verify emfor_*.deb.asc emfor_*.deb` and `sha256sum -c SHA256SUMS`.

**Status**: the script was run only with a throwaway key, in Rocky Linux 9
(rpm 4.16.1.3), for RSA 4096 and for ed25519: both verify, a changed byte
fails, and an rpm that is not signed, or whose key is not imported, does not
report `signatures OK`. There is no release key yet, no release has been
signed, and the key's fingerprint is published nowhere; until then the
packages stay unsigned. Not tried: a hardware key, a passphrase-protected key,
other distributions, an apt or dnf repository.

## What a package installs

| Path | |
| --- | --- |
| `/usr/bin/emfor`, `/usr/bin/emfor-check` | The daemon and the plugin binary with the protocol checks. Built without `EMFOR_PREFIX`, so the config path is `/etc/emfor/emfor.toml`. |
| `/usr/lib/systemd/system/emfor.service` | [`common/emfor.service`](common/emfor.service): the hardened unit of [`examples/systemd/`](../examples/systemd/emfor.service) with the binary under `/usr/bin`. |
| `/etc/emfor/emfor.toml` | A config that only sets `include_dir = "conf.d"`: no service until you add one. Kept on upgrade (a conffile). |
| `/etc/emfor/conf.d/` | For the services, one file per group (`01-`, `10-`, `99-` prefixes); a `README` explains it. |
| `/usr/share/doc/emfor/` | The commented example config, the Prometheus rules (`examples/prometheus/`) and the manual (`manual/`). In the deb also the license notices, `THIRD-PARTY` and `COPYRIGHT-rust-std.html`, next to `copyright`. |
| `/usr/share/licenses/emfor/` | rpm only: `LICENSE`, `THIRD-PARTY` and `COPYRIGHT-rust-std.html`. |

Both packages depend on `ca-certificates`: an http check with
`scheme = "https"` and certificate verification on builds its client with the
system's root certificates, and without them it fails with `cannot build http
client` (plain `scheme = "http"` and `tls_verify = false` need none); the TLS
checks of `emfor-check` use them too when `ca_file` is not set.

The store is in `/var/lib/emfor`, which the unit creates (`StateDirectory`).
The scripts create the user and group `emfor`, and make `/etc/emfor` and
`/etc/emfor/conf.d` owned by root and mode 0755: emfor refuses a config
directory that group or others can write, or that a user other than root or
the user emfor runs as owns.

- **deb**: the service is enabled and started when the package is installed
  (the Debian convention); `dpkg -r` keeps the config, `dpkg -P` removes the
  config and `/var/lib/emfor`; the user stays.
- **rpm**: the service is not enabled: run `systemctl enable --now emfor`
  when the config is ready. An upgrade restarts a running daemon.

## What has been tested

On an arm64 machine, in containers (Debian 12 and Rocky Linux 9): the deb
and the rpm install; the user, the directories and their modes are right;
`emfor check-config` passes as the `emfor` user; the daemon starts as that
user and creates the store; remove, purge and upgrade over a modified config
behave as above. The deb was also run under systemd 252 as PID 1 in a Debian
12 container: the postinst enables and starts the unit, the daemon runs as
`emfor` under the unit's hardening with tcp, http, exec and `emfor-check
dns` checks, `systemctl reload` refuses a conf.d file that others can write
and the daemon keeps running, `restart` with an invalid config leaves the
unit retrying until its start limit (`systemctl reset-failed` after the
fix), and a killed daemon is started again. The rpm was run under systemd as
PID 1 in a Rocky Linux 9 container by `tools/rpm-release-test.sh`: install
(not enabled), start, reload, `emfor status --json`, stop, `rpm -V`, removal
(a changed config stays as `.rpmsave`, the user and the data stay),
reinstall, an upgrade from the previous release (the daemon is restarted, a
changed `emfor.toml` stays) and a downgrade back. The deb of 0.8.0 was run
by `tools/deb-host-test.sh` on Ubuntu 24.04.5 arm64 in a virtual machine
with its own systemd (255) and journal: install (enabled and started),
reload, restart, a killed daemon, `dpkg -V`, removal, purge, an upgrade from
0.7.1 over a changed `emfor.toml` (kept, the daemon restarted, the state
history too) and a downgrade back. **Not tested**: a physical machine, and
other distributions than the ones named in this section. The rpm was also run
(by hand, not with its script) on Rocky Linux 9.9 in a virtual machine with its
own systemd and SELinux enforcing and the `targeted` policy: the daemon is
`unconfined_service_t` and raised no denial (manual chapter 13), and an upgrade
from 0.7.0 over a changed `emfor.toml` (whose packaged version had changed)
kept the admin's file, wrote `emfor.toml.rpmnew`, restarted the daemon and
downgraded back.

On x86-64 the Packages workflow ran the two scripts on 2026-11-30, on the
commit of 0.8.1: `tools/deb-host-test.sh` passed on the runner, a virtual
machine with Ubuntu 26.04.1 and systemd 259, and `tools/rpm-release-test.sh`
in a Rocky Linux 9 container, each with an upgrade from the packages built from
the tag v0.8.0 (0.8.0-1 to 0.8.1-1: the daemon is restarted, a changed
`emfor.toml` and the state history stay) and a downgrade back. The packaged
`emfor.toml` was the same in both, so no `.rpmnew` was tested. The workflow
tests its own build, not the files attached to the release.

The `libemfor` packages of 0.8.0 plus the changes not yet released were run
by `tools/libemfor-package-test.sh` on arm64 and x86-64: in Debian 11 both
debs install and verify, `clients/c/example.c` builds with `pkg-config` and
gets a backend from a running daemon, it still runs without `libemfor-dev`, and
removal leaves no library; in Rocky Linux 9.9 both rpms install and verify (the
devel one without `pkg-config`, which that image lacks), the program built in
Debian gets a backend, and removal leaves no library. **Not tested**: building
against the devel rpm, an upgrade between two releases of the library, and the
other clients over the packaged library.

**RHEL 8 and its relatives are not supported.** The packages are built with
glibc 2.31 and `/usr/bin/emfor` needs symbols up to `GLIBC_2.30`; RHEL 8 has
glibc 2.28, so the binary does not start there. Use RHEL 9 or later.
