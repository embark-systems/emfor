# FreeBSD port of emfor

A copy of the port `net-mgmt/emfor`, which is in the FreeBSD ports tree (0.7.1
there). The ports tree is the master; this copy is for trying a release before
it gets there. It builds `emfor` and `emfor-check`
from the GitHub release, installs its rc.d script (`files/emfor.in`) and a
sample config from the source's `examples/`, and creates the `emfor` user and the store
directory.

Built and installed on FreeBSD 15.1-RELEASE (arm64, in a VM) with the
2026Q4 ports branch and the `rust` package; see [Checked](#checked). Not
run by the project on 14.x or amd64.

## Files

| File | Contents |
| --- | --- |
| `Makefile` | The port. `DISTVERSION` follows the emfor release. |
| `pkg-descr` | Package description. |
| `Makefile.crates` | Every crate in the release's `Cargo.lock`, as `CARGO_CRATES`. `USES=cargo` includes it from the port's directory. |
| `files/emfor.in` | The rc.d script, installed by `USE_RC_SUBR`, which fills in `%%PREFIX%%`. It is the only copy: to use it without the port, see [Running on FreeBSD](../../docs/manual/04-installing.md#freebsd). |

## Making the port

In a ports tree (or an overlay), as root:

```sh
mkdir -p /usr/ports/net-mgmt/emfor
cp -R Makefile Makefile.crates pkg-descr files /usr/ports/net-mgmt/emfor/
cd /usr/ports/net-mgmt/emfor
make makesum                           # fetches the release and every crate
```

`USERS` and `GROUPS` need an `emfor` entry in `/usr/ports/UIDs` and
`/usr/ports/GIDs`; in a private tree, pick ids that are free there. Then:

```sh
make stage check-plist
make install
```

or `poudriere testport -o net-mgmt/emfor`.

## For a new release

`DISTVERSION` and `Makefile.crates` change with each release
([RELEASING.md](../../RELEASING.md)); `clients/rust/tests/versions.rs`
fails until both match the workspace. `Makefile.crates` comes from the
repository's `Cargo.lock`. [tools/dependabot-apply.sh](../../tools/dependabot-apply.sh)
writes it; with a pull request number it first applies that Dependabot update.
By hand:

```sh
awk '/^name = /{n=$3} /^version = /{v=$3}
     /^source = "registry\+/{gsub(/"/,"",n); gsub(/"/,"",v); print n"-"v}' Cargo.lock |
  awk 'NR==1{printf "CARGO_CRATES=\t%s", $0; next}
       {printf " \\\n\t\t%s", $0} END{print ""}' > packages/freebsd/Makefile.crates
```

On FreeBSD, `make cargo-crates` lists the crates too. It extracts the
source into `work/` first, so run `make clean` after it: a `work/`
extracted before `Makefile.crates` listed the crates has none of them,
and the build stops at `no matching package named ...`.

## What it installs

| Path | |
| --- | --- |
| `${PREFIX}/bin/emfor` | The daemon and `emfor status`. Built with `EMFOR_PREFIX=${PREFIX}`, so its default config is `${PREFIX}/etc/emfor/emfor.toml`. |
| `${PREFIX}/bin/emfor-check` | The redis, MySQL/MariaDB, PostgreSQL, LDAP, DNS, RADIUS, SIP, Diameter, SMTP, AMQP, MongoDB, gRPC, QUIC and HTTP/3 checks; point a plugin's `command` at it. |
| `${PREFIX}/etc/rc.d/emfor` | `files/emfor.in`, installed by `USE_RC_SUBR`. `daemon(8)` restarts `emfor` 2 seconds after it exits. |
| `${PREFIX}/etc/emfor/emfor.toml.sample` | `examples/emfor.toml` with `[store] path = "/var/db/emfor/state.mdb"`; copied to `emfor.toml` on first install. |
| `${PREFIX}/etc/emfor/conf.d` | An empty directory (root:wheel, 0755) for `include_dir`; the sample config leaves `include_dir` commented out. Files in it must not be writable by group or others. |
| `/var/db/emfor` | The store's directory, owned by `emfor`. |
| `${PREFIX}/share/emfor/THIRD-PARTY` | The license notices of the crates linked into the two programs and of the C code they bundle, written at build time by [tools/third-party-notices.py](../../tools/third-party-notices.py) (the port needs Python to build). |

The store is in `/var/db/emfor`, where FreeBSD keeps daemon state, not
in `/var/lib/emfor`, the default of the daemon and of every client. The
sample config sets the daemon's path; give each application on the host
`EMFOR_STORE=/var/db/emfor/state.mdb` (or the store path its client
takes), or it looks in `/var/lib/emfor`.

After installing, edit `${PREFIX}/etc/emfor/emfor.toml`, then:

```sh
emfor check-config
sysrc emfor_enable=YES
service emfor start
emfor status
```

`libemfor` and the Go, Python, Perl and PHP clients are not part of this
port.

## Checked

On FreeBSD 15.1-RELEASE (arm64), with the ports tree on the same branch as
the packages (`quarterly`, 2026Q4: its `lang/rust` matched the installed
`rust` 1.98.1 package; a `main` ports tree wants a newer rust and builds
it from source):

- `make makesum`, then `make stage check-plist`: no plist issues. The
  build takes about 2.5 minutes on 4 cores.
- **TLS library.** rustls uses `aws-lc-sys`, which builds AWS-LC with
  cmake. `USES=cargo` adds `cmake:devel/cmake-core` to `BUILD_DEPENDS` by
  itself; `libclang` is not needed.
- `make install`, then `emfor check-config`, `service emfor start` and
  `emfor status` with the sample config: the daemon runs as `emfor`, the
  store is `/var/db/emfor/state.mdb`, and its log reaches syslog.
- `pkg delete emfor` leaves `/var/db/emfor` while the store is in it.
- **The rc.d script**: `tests/resolver/freebsd.sh` passes (start, reload,
  an invalid config refused, restart after a kill, stop).

`make test` runs the whole workspace's tests, some of which start daemons
on loopback ports; they are not needed to build the package.

For 0.8.1, the port was built again in a clean chroot of the
15.1-RELEASE base (arm64), with `rust`, `cmake-core`, `pkgconf` and
`python312` from the `latest` packages and a tarball of the source made
before the release: `make makesum`, then, with no `resolv.conf`, `stage`,
`check-plist`, `stage-qa` and `package`. The package holds
`share/emfor/THIRD-PARTY`, has no run dependencies, and its
`emfor --version` runs. The toolchain's `COPYRIGHT-library.html` was
removed first: writing the notices does not need it. The package was not
installed with `pkg` or started as a service there.
