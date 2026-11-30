#!/bin/sh
# Test the libemfor packages that packages/build.sh made, in containers:
#
#   tools/libemfor-package-test.sh [DIST_DIR]      # default packages/dist
#
# It needs docker and the image of packages/build.sh (Debian 11 with a C
# compiler), starts ROCKY_IMAGE (default rockylinux:9) too, and takes one
# package of each kind from DIST_DIR, with the emfor deb for a daemon to read
# from. The packages must match the host's architecture. Nothing is downloaded
# inside the containers.
#
# In Debian: the two debs install and verify clean; clients/c/example.c builds
# with pkg-config and, loading the installed libemfor, gets a backend from a
# running daemon; it still runs without libemfor-dev; removal leaves no library.
# In Rocky Linux: the two rpms install and verify clean (the devel one without
# pkg-config, which the image lacks), the runtime one provides the soname, the
# same program (built in Debian) gets a backend, and removal leaves no library.
# Nothing is compiled against the devel rpm there (the image has no compiler).
set -eu

failed=0
ok() { echo "ok: $*"; }
fail() { echo "FAIL: $*"; failed=1; }
check() { # check DESCRIPTION COMMAND...
    desc=$1; shift
    if "$@" >/dev/null 2>&1; then ok "$desc"; else fail "$desc"; fi
}
finish() {
    if [ "$failed" = 0 ]; then
        echo "all checks passed"
        exit 0
    fi
    echo "some checks FAILED"
    exit 1
}
# Start the daemon $1 on a store of its own, and wait for the program
# /out/example to get its backend.
ask_daemon() {
    mkdir -p /tmp/t
    cat > /tmp/t/emfor.toml <<'EOF'
[store]
path = "/tmp/t/state.mdb"

[services."probe.svc.emfor"]
check = "exec"
interval = "1s"
timeout = "500ms"
backends = ["127.0.0.1:9"]
check_options = { command = ["/bin/true"] }
EOF
    "$1" server --config /tmp/t/emfor.toml > /tmp/t/daemon.log 2>&1 &
    daemon=$!
    n=0
    answer=
    while [ "$n" -lt 20 ]; do
        answer=$(EMFOR_STORE=/tmp/t/state.mdb /out/example probe.svc.emfor 2>&1) && break
        n=$((n + 1))
        sleep 0.5
    done
    if [ "$answer" = 127.0.0.1:9 ]; then
        ok "the program gets the backend from the daemon"
    else
        fail "the program gets the backend from the daemon (answer: $answer)"
        tail -5 /tmp/t/daemon.log
    fi
}

# ---------------------------------------------------------------- Debian
if [ "${1:-}" = "--debian" ]; then
    echo "== Debian: $(. /etc/os-release && echo "$PRETTY_NAME"), $(uname -m)"
    check "install the emfor deb" dpkg -i /dist/emfor_*.deb
    check "install the libemfor debs" dpkg -i /dist/libemfor[0-9]*.deb /dist/libemfor-dev_*.deb
    runtime=$(dpkg-deb -f /dist/libemfor[0-9]*.deb Package)
    abi=${runtime#libemfor}
    version=$(dpkg-deb -f /dist/libemfor[0-9]*.deb Version)
    libdir=/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)
    echo "package: $runtime $version"
    verify=$(dpkg -V "$runtime" libemfor-dev 2>&1 || :)
    if [ -z "$verify" ]; then ok "dpkg -V reports nothing"; else fail "dpkg -V reports: $verify"; fi
    if [ "$(pkg-config --modversion emfor)" = "${version%-*}" ]; then ok "pkg-config knows version ${version%-*}"; else fail "pkg-config knows version ${version%-*}"; fi
    if ldconfig -p | grep -q "libemfor.so.$abi "; then ok "ldconfig knows libemfor.so.$abi"; else fail "ldconfig knows libemfor.so.$abi"; fi
    if grep -q 'Third-party software in libemfor' "/usr/share/doc/$runtime/THIRD-PARTY" \
        && grep -q '^lmdb-master-sys ' "/usr/share/doc/$runtime/THIRD-PARTY" \
        && [ -s "/usr/share/doc/$runtime/COPYRIGHT-rust-std.html" ]; then
        ok "the license notices are installed"
    else
        fail "the license notices are installed"
    fi
    # shellcheck disable=SC2046 # pkg-config prints several words
    check "example.c builds with pkg-config" \
        cc -std=c11 -Wall -Wextra -Werror /example.c $(pkg-config --cflags --libs emfor) -o /out/example
    if ldd /out/example | grep -q "libemfor.so.$abi => .*$libdir/libemfor.so.$abi "; then ok "it loads the installed library"; else fail "it loads the installed library: $(ldd /out/example | grep emfor)"; fi
    ask_daemon /usr/bin/emfor
    cp /usr/bin/emfor /out/emfor
    check "remove libemfor-dev" dpkg -r libemfor-dev
    if [ ! -e /usr/include/emfor/emfor.h ] && [ ! -e "$libdir/libemfor.so" ]; then ok "the header and the .so link are gone"; else fail "the header and the .so link are gone"; fi
    if [ "$(EMFOR_STORE=/tmp/t/state.mdb /out/example probe.svc.emfor 2>&1)" = 127.0.0.1:9 ]; then ok "the program runs without libemfor-dev"; else fail "the program runs without libemfor-dev"; fi
    kill "$daemon"
    check "remove $runtime" dpkg -r "$runtime"
    if ! ls "$libdir"/libemfor* >/dev/null 2>&1 && ! ldconfig -p | grep -q libemfor; then ok "no library is left"; else fail "no library is left"; fi
    finish
fi

# ------------------------------------------------------------ Rocky Linux
if [ "${1:-}" = "--rocky" ]; then
    echo "== Rocky Linux: $(. /etc/os-release && echo "$PRETTY_NAME"), $(uname -m)"
    runtime=$(ls /dist/libemfor-[0-9]*.rpm)
    devel=$(ls /dist/libemfor-devel-*.rpm)
    version=$(rpm -qp --qf '%{VERSION}' "$runtime")
    echo "package: $(rpm -qp "$runtime")"
    soname=$(rpm -qp --provides "$runtime" | sed -n 's/^\(libemfor\.so\.[0-9.]*\)()(64bit).*/\1/p')
    if [ -n "$soname" ]; then ok "the rpm provides $soname"; else fail "the rpm provides the soname"; fi
    check "install the runtime rpm" rpm -i "$runtime"
    # The devel rpm needs pkg-config (rpm reads that from the .pc), which the
    # bare image does not have and dnf would fetch: check that it is the only
    # thing missing, and install without it.
    missing=$(rpm -i --test "$devel" 2>&1 | sed -n 's/^\t\([^ ]*\) is needed by .*/\1/p')
    if command -v pkg-config >/dev/null 2>&1; then
        check "install the devel rpm" rpm -i "$devel"
    else
        if [ "$missing" = /usr/bin/pkg-config ]; then ok "the devel rpm misses only pkg-config"; else fail "the devel rpm misses: $missing"; fi
        check "install the devel rpm without it" rpm -i --nodeps "$devel"
    fi
    verify=$(rpm -V --nodeps libemfor libemfor-devel 2>&1 || :)
    if [ -z "$verify" ]; then ok "rpm -V reports nothing"; else fail "rpm -V reports: $verify"; fi
    if ldconfig -p | grep -q "$soname "; then ok "ldconfig knows $soname"; else fail "ldconfig knows $soname"; fi
    if [ -s /usr/include/emfor/emfor.h ] && grep -q "^Version: $version\$" /usr/lib64/pkgconfig/emfor.pc \
        && grep -q 'lib64$' /usr/lib64/pkgconfig/emfor.pc && [ -e /usr/lib64/libemfor.so ]; then
        ok "the header, the .pc and the .so link are there"
    else
        fail "the header, the .pc and the .so link are there"
    fi
    if [ -s /usr/share/licenses/libemfor/THIRD-PARTY ] && [ -s /usr/share/licenses/libemfor/LICENSE ]; then ok "the license files are installed"; else fail "the license files are installed"; fi
    ask_daemon /out/emfor
    kill "$daemon"
    check "remove the rpms" rpm -e libemfor-devel libemfor
    if ! ls /usr/lib64/libemfor* >/dev/null 2>&1 && [ ! -e /usr/include/emfor ]; then ok "no library or header is left"; else fail "no library or header is left"; fi
    finish
fi

# ---------------------------------------------------------------- outside
cd "$(dirname "$0")/.."
dist=${1:-packages/dist}
[ -d "$dist" ] || { echo "usage: tools/libemfor-package-test.sh [DIST_DIR]" >&2; exit 2; }
dist=$(cd "$dist" && pwd)
for pattern in 'emfor_*.deb' 'libemfor[0-9]*.deb' 'libemfor-dev_*.deb' 'libemfor-[0-9]*.rpm' 'libemfor-devel-*.rpm'; do
    # shellcheck disable=SC2086 # the pattern is expanded on purpose
    set -- "$dist"/$pattern
    if [ "$#" != 1 ] || [ ! -f "$1" ]; then
        echo "$dist needs exactly one $pattern" >&2
        exit 2
    fi
done
share=$(mktemp -d "${TMPDIR:-/tmp}/libemfor-test.XXXXXX")
trap 'rm -rf "$share"' EXIT
trap 'exit 130' INT TERM

status=0
docker run --rm --pull=never --network none -v "$dist":/dist:ro -v "$share":/out \
    -v "$PWD/clients/c/example.c":/example.c:ro \
    -v "$PWD/tools/libemfor-package-test.sh":/test.sh:ro \
    "${PACKAGES_IMAGE:-emfor-packages}" sh /test.sh --debian || status=1
if [ -x "$share/example" ] && [ -x "$share/emfor" ]; then
    docker run --rm --network none -v "$dist":/dist:ro -v "$share":/out \
        -v "$PWD/tools/libemfor-package-test.sh":/test.sh:ro \
        "${ROCKY_IMAGE:-rockylinux:9}" sh /test.sh --rocky || status=1
else
    echo "the Rocky Linux checks did not run: no program from the Debian ones" >&2
    status=1
fi
exit "$status"
