# Releasing emfor

One release covers the daemon, `emfor-check`, `libemfor` and every client:
they share one version number, and `libemfor` must come from the same
release as the daemon. A release is a tag `vX.Y.Z` with a GitHub Release,
plus a tag `clients/go/vX.Y.Z` for the Go client. The Release holds the source
and, attached in step 7, deb and rpm packages.

The steps below use `X.Y.Z` for the new version.

## 1. Start from a clean main

```sh
git switch main
git pull
git status            # nothing to commit
```

## 2. Set the version

Change the current version to `X.Y.Z` in each of these:

| File | What |
| --- | --- |
| `Cargo.toml` | `version` under `[workspace.package]`; every crate inherits it |
| `clients/python/pyproject.toml` | `version` |
| `clients/python/emfor/__init__.py` | `__version__` (also names the `libemfor.so.X.Y` it looks for) |
| `clients/perl/lib/Emfor.pm` | `our $VERSION` |
| `clients/php/emfor.c` | `PHP_EMFOR_VERSION` |
| `clients/go/README.md` | the `go get ...@vX.Y.Z` line |
| `docs/manual/04-installing.md`, `docs/manual/09-clients*.md` and the same files in `docs/manual.zh_TW/` | every `vX.Y.Z` tag in an install command (`go get`, `git clone --branch`, `pip install`, the Cargo `tag`) and the deb and rpm file names; the deb name `libemfor0.Y` of the library in `04-installing.md`; on the client pages also the release they describe, the `libemfor.so.X.Y` name and, on the Rust page, the `lmdb-master-sys` version of `Cargo.lock` |
| `README.md`, `02-quick-start.md` and `18-config-reference.md` in `docs/manual/` and `docs/manual.zh_TW/` | the release the manual and the key list describe, and the output of `emfor --version` |
| `docs/compatibility.md`, `clients/python/README.md` | the `libemfor.so.X.Y` example (the Python one also `libemfor.X.Y.dylib`) |
| `packages/freebsd/Makefile` | `DISTVERSION` |

Then run `cargo build` so `Cargo.lock` takes the new version, and
regenerate `packages/freebsd/Makefile.crates` from it with the command in
[packages/freebsd/README.md](packages/freebsd/README.md#for-a-new-release).
The port is in the FreeBSD ports tree as `net-mgmt/emfor`; `packages/freebsd/` is a
copy. After the release, send the same change (`DISTVERSION`, `Makefile.crates`,
`distinfo` from `make makesum`) to the ports tree as an update of that port.
The deb and rpm take their version from `Cargo.toml`: nothing else to change
([packages/README.md](packages/README.md)). The tests in
`clients/rust/tests/versions.rs` fail until the files above match
`Cargo.toml` and `Makefile.crates` matches `Cargo.lock`. In the manual they
do not check the statements that something was run or tested with a release,
or which version the FreeBSD ports tree had at the time of writing: change
those only when they are true.

If the release changes the store format (`meta/schema_version`, see
`docs/spectra/specs/state-store/spec.md`) or the plugin protocol, say so at
the top of the changelog entry: every client and plugin must then be
upgraded with the daemon.

## 3. Write the changelog

Add a section at the top of `CHANGELOG.md`, below the title:

```markdown
## X.Y.Z — YYYY-MM-DD
```

Right under that heading put **Breaking**: every change to an interface that
[docs/compatibility.md](docs/compatibility.md) lists as stable (config,
commands and exit statuses, `status --json`, the store, the client API,
metrics, DNS answers, the plugin protocol), including a default that changes,
a value that used to be accepted and is refused now, and a field that can
take a new kind of value. Write `Breaking: none.` when there is nothing; the
heading is there on every release so that nobody has to read the whole entry
to find out. Then **Upgrading**: what has to happen in what order (upgrade all
peer members before turning on a new `cipher`, for example) and what a
downgrade does (a config that uses a key added in this release fails
`check-config` on the older one).

Group the rest of the changes as the 0.1.0 entry does (Daemon, emfor-check,
Clients, Deployment), and update **Known limits**: drop what was fixed, add what is
new. Links go to files in the repository by relative path
(`docs/performance.md`); step 7 makes them absolute for the GitHub Release.

## 4. Check

On macOS and in the Debian image `emfor-clients-test`:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test -p emfor-client --doc
make -C clients test
```

`make -C clients test` needs every client's toolchain; on a Mac without
PHP, run `make -C clients perl` there (it runs C, Go, Python and Perl in
turn) and leave PHP to the Debian run.

For the Debian run, build the image from `tests/clients/Dockerfile` once,
then run the same commands in it. The named volumes keep the cargo
registry and build output between runs:

```sh
docker build -t emfor-clients-test tests/clients
docker run --rm -v "$PWD":/src -w /src \
  -v emfor-clients-cargo:/usr/local/cargo/registry \
  -v emfor-clients-target:/src/target \
  -v emfor-clients-gocache:/root/.cache/go-build \
  emfor-clients-test sh -c '
    rustup component add clippy rustfmt &&
    cargo fmt --check &&
    cargo clippy --workspace --all-targets --all-features -- -D warnings &&
    cargo test --workspace --all-features &&
    cargo test -p emfor-client --doc &&
    make -C clients test'
```

The container installs `libemfor` into `clients/build/prefix`, which macOS
uses too, and its pkg-config file points at `/src`. `make` reinstalls it
on every run, so the checks are not affected; but before building against
`clients/build/prefix` by hand on macOS (step 8), run
`make -C clients/go libemfor` there first.

### The workflows that do not run on a push

`ci.yml` runs on every push. The other workflows run once a week and by
hand, so a release is the one time they all run together: Integrations
(emfor with nginx, HAProxy, Prometheus, Caddy, Vector and the rest), CodeQL
and Fuzz. Packages (the x86-64 deb and rpm, step "The packages on x86-64"
below) runs by hand only. Start them on the pushed `main`, before step 6,
and wait for all of them:

```sh
gh workflow run Integrations
gh workflow run CodeQL
gh workflow run Fuzz
gh workflow run Packages
gh run list --limit 8 --json name,status,conclusion
```

Each must end `success`, and CodeQL must leave no new open alert. A failure
stops the release: fix it, push, and start that workflow again. Check the
workflow names with `gh workflow list`. This does not replace step 5, which
runs the fuzz targets here for 10 minutes each.

### The rpm under systemd

Every release ships the rpm: test it before tagging with
[tools/rpm-release-test.sh](tools/rpm-release-test.sh). It starts Rocky Linux 9
with systemd as PID 1 in docker, and checks install, start, reload, stop,
`rpm -V`, removal and reinstall; with the previous release's rpm as second
argument it also checks an upgrade and a downgrade. Build the previous rpm in a
worktree of its tag, and the new one here:

```sh
git worktree add ../emfor-prev vPREVIOUS
(cd ../emfor-prev && packages/build.sh)
cp ../emfor-prev/packages/dist/emfor-*.rpm /tmp/emfor-prev.rpm
git worktree remove --force ../emfor-prev
packages/build.sh
tools/rpm-release-test.sh packages/dist/emfor-X.Y.Z-1.*.rpm /tmp/emfor-prev.rpm
```

It must end with `all checks passed`. Run it once on a Rocky Linux VM by hand
if you can: a container is not a real host and has no SELinux. Only what was
run may be listed as tested in [packages/README.md](packages/README.md) and
chapter 4 of the manual.

### The packages on x86-64

The Packages workflow (`.github/workflows/packages.yml`) builds the deb and
rpm on an x86-64 runner (under emulation here it is slow), and tests them with
an upgrade from the newest `v*` tag and a downgrade back: the deb on the
runner itself, an Ubuntu machine with systemd, by
[tools/deb-host-test.sh](tools/deb-host-test.sh), and the rpm by
`tools/rpm-release-test.sh`. Both must end with `all checks passed`.

`tools/deb-host-test.sh` also runs on a Debian or Ubuntu test machine, as
root; it installs and purges emfor there, so not on one that has emfor:

```sh
sudo tools/deb-host-test.sh --yes NEW.deb PREVIOUS.deb
```

## 5. Fuzz

Run every fuzz target in [fuzz/](fuzz/README.md) for 10 minutes. This
needs `cargo-fuzz` and a nightly toolchain (`cargo install cargo-fuzz`,
`rustup toolchain install nightly`):

```sh
cd fuzz
mkdir -p corpus/plugins corpus/peers corpus/dns corpus/store_pages   # the first run of a target needs its directory
cargo +nightly fuzz run -O plugins corpus/plugins seeds/plugins -- -len_control=0 -max_total_time=600
cargo +nightly fuzz run -O peers corpus/peers seeds/peers -- -max_total_time=600
cargo +nightly fuzz run -O dns corpus/dns seeds/dns -- -max_total_time=600
cargo +nightly fuzz run -O store_pages corpus/store_pages seeds/store_pages -- -len_control=0 -max_total_time=600
for t in metrics plugin_line config; do
  cargo +nightly fuzz run -O "$t" -- -max_total_time=600 || break
done
cd ..
```

These `-O` builds keep overflow checks and debug assertions on
(`fuzz/Cargo.toml`), and every input runs on a 2 MiB stack like a tokio
worker's ([fuzz/README.md](fuzz/README.md)).

Each run must end with `Done N runs in 601 second(s)` and leave nothing in
`fuzz/artifacts/`. A crash stops the release: fix it in its own commit,
with a test that reproduces it, run that target again, and go back to
step 4.

The first run after step 2 updates the emfor versions in
`fuzz/Cargo.lock`; it goes into the release commit. `fuzz/corpus/` keeps
what the fuzzer found and makes the next release's run start from there;
it is not committed.

## 6. Commit, tag and push

```sh
git commit -am "Release X.Y.Z"
git push
git tag -a vX.Y.Z -m "emfor X.Y.Z"
git tag -a clients/go/vX.Y.Z -m "emfor Go client X.Y.Z"
git push origin vX.Y.Z clients/go/vX.Y.Z
```

Once there is a release key (none yet: see [packages/README.md](packages/README.md#signing)
and its status), make the two tags signed, `git tag -s -a vX.Y.Z ...` and
`git tag -s -a clients/go/vX.Y.Z ...`, with `user.signingkey` set to that key,
and check them with `git tag -v vX.Y.Z`. Until then they are annotated, not
signed, and that is what the project says it does.

Never move or delete a pushed tag: the Go module proxy keeps what it first
saw for `clients/go/vX.Y.Z`, so a moved tag gives Go users a different
package than the repository shows. Fix a bad release with a new version.

## 7. Publish the GitHub Release

Take the version's changelog section, make its relative links absolute
for the tag (anchors such as `#peers` included), and publish it:

```sh
awk '/^## X.Y.Z /{f=1;next} /^## /{f=0} f' CHANGELOG.md \
  | sed -E 's#\]\(([^):]+)\)#](https://github.com/embark-systems/emfor/blob/vX.Y.Z/\1)#g' \
  > /tmp/emfor-notes.md
grep -o '\]([^)]*)' /tmp/emfor-notes.md | grep -v '](https://'   # must print nothing
gh release create vX.Y.Z --title "emfor X.Y.Z" --notes-file /tmp/emfor-notes.md --verify-tag
```

Open each link in the published Release once.

### Packages and their signatures

Every Release carries the deb and rpm of `emfor` and of `libemfor` for x86-64
and arm64, with a `SHA256SUMS` of the twelve files. Build them from the tag, in
a worktree of it. The commands here are for an arm64 machine, which builds the
x86-64 packages under emulation. `packages/build.sh` empties `packages/dist/`
of packages, so copy them out after each run:

```sh
git worktree add /tmp/emfor-release vX.Y.Z
mkdir /tmp/emfor-dist /tmp/emfor-dist/arm64 /tmp/emfor-dist/amd64   # if it is left from before, remove it
(cd /tmp/emfor-release && packages/build.sh &&
  cp packages/dist/*.deb packages/dist/*.rpm /tmp/emfor-dist/arm64/)
(cd /tmp/emfor-release && PLATFORM=linux/amd64 packages/build.sh &&
  cp packages/dist/*.deb packages/dist/*.rpm /tmp/emfor-dist/amd64/)
git worktree remove --force /tmp/emfor-release
ls /tmp/emfor-dist/*                    # six packages in each
```

Test the files you are going to attach; `/tmp/emfor-prev.rpm` is the previous
release's rpm of [step 4](#the-rpm-under-systemd). The x86-64 `libemfor`
packages need an x86-64 Rocky Linux image under a tag of its own.
`docker pull --platform` moves the tag `rockylinux:9`, which the test scripts
use by default, so keep it and put it back:

```sh
tools/libemfor-package-test.sh /tmp/emfor-dist/arm64
tools/rpm-release-test.sh /tmp/emfor-dist/arm64/emfor-X.Y.Z-1.aarch64.rpm /tmp/emfor-prev.rpm

docker tag rockylinux:9 emfor-rocky-keep
docker pull --platform linux/amd64 rockylinux:9 && docker tag rockylinux:9 emfor-rocky-amd64
docker tag emfor-rocky-keep rockylinux:9 && docker rmi emfor-rocky-keep
PACKAGES_IMAGE=emfor-packages-linux-amd64 ROCKY_IMAGE=emfor-rocky-amd64 \
  tools/libemfor-package-test.sh /tmp/emfor-dist/amd64
```

Each test must end with `all checks passed`. None of these runs the x86-64
`emfor` packages under systemd: the Packages workflow
([above](#the-packages-on-x86-64)) does that, on its own build of the same
commit.

Put the packages and their checksums together, attach them, and compare what
GitHub received:

```sh
mkdir /tmp/emfor-assets
cp /tmp/emfor-dist/*/* /tmp/emfor-assets/
(cd /tmp/emfor-assets && LC_ALL=C shasum -a 256 *.deb *.rpm > SHA256SUMS)   # sha256sum on Linux
gh release upload vX.Y.Z /tmp/emfor-assets/*
gh api repos/embark-systems/emfor/releases/tags/vX.Y.Z \
  --jq '.assets[] | select(.name | test("[.](deb|rpm)$")) | "\(.digest | ltrimstr("sha256:"))  \(.name)"' \
  | LC_ALL=C sort > /tmp/emfor-remote.sums
LC_ALL=C sort /tmp/emfor-assets/SHA256SUMS | diff - /tmp/emfor-remote.sums    # prints nothing
```

Then add a `### Packages` section to the Release's notes. It says what the
packages were built from and on what, that they are not signed, that
`sha256sum -c SHA256SUMS --ignore-missing` shows that a download is complete and
unchanged but not who made it, and what was tested with these files and what was
not (list only what was run):

```sh
gh release view vX.Y.Z --json body --jq .body > /tmp/emfor-notes.md
# add the section to /tmp/emfor-notes.md
gh release edit vX.Y.Z --notes-file /tmp/emfor-notes.md
```

There is no release key yet, so the packages are attached unsigned. With a
release key, sign them before the upload and attach what a user needs to check
them, in the same Release. `tools/sign-packages.sh sign` writes `SHA256SUMS`
itself, after it has signed (signing changes an rpm), and needs Linux for
`rpmsign`. In place of the `shasum` line:

```sh
SIGN_KEY=<fingerprint> tools/sign-packages.sh sign /tmp/emfor-assets
tools/sign-packages.sh verify /tmp/emfor-assets   # clean Debian and Rocky containers, public key only
```

The key's fingerprint is published in `SECURITY.md` and in the manual, so that
a user can compare it with the key in the Release; do that in the commit of the
first signed release, not later, and change what the manual says about unsigned
packages in the same commit.

## 8. Check the Go client

Outside the repository, with `libemfor` X.Y.Z installed:

```sh
mkdir /tmp/emfor-go && cd /tmp/emfor-go
go mod init example.com/check
go get github.com/embark-systems/emfor/clients/go@vX.Y.Z
```

`go get` must download `vX.Y.Z`; a program importing the package must
build with `pkg-config emfor` finding the installed `libemfor`.
