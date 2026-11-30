#!/bin/sh
# Make the deb and rpm packages of libemfor, the C client library, into
# packages/dist/. packages/build.sh runs this inside its container, which has
# cargo-c, dpkg-dev and rpm:
#
#   libemfor<soname version>_<version>-1_<arch>.deb   the shared library
#   libemfor-dev_<version>-1_<arch>.deb               header, .so link, .pc
#   libemfor-<version>-1.<arch>.rpm                   the shared library
#   libemfor-devel-<version>-1.<arch>.rpm             header, .so link, .pc
#
# The static library is not packaged: it carries the symbols of the bundled
# LMDB, which clash with another LMDB in the same program.
set -eu
umask 022
cd "$(dirname "$0")/.."
dist=$PWD/packages/dist
work=${CARGO_TARGET_DIR:-$PWD/target}/libemfor
multiarch=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
debarch=$(dpkg --print-architecture)
rm -rf "$work"
mkdir -p "$work" "$dist"

# The license notices of what is linked into the library.
python3 tools/third-party-notices.py --library --out "$work/notices"

install_tree() { # LIBDIR DESTDIR
    (cd clients/rust && cargo cinstall --release --locked --features capi \
        --prefix /usr --libdir "$1" --pkgconfigdir "$1/pkgconfig" --destdir "$2")
}

# ------------------------------------------------------------------ deb
libdir=/usr/lib/$multiarch
install_tree "$libdir" "$work/deb-install"
built=$work/deb-install$libdir
version=$(sed -n 's/^Version: //p' "$built/pkgconfig/emfor.pc")
soname=$(objdump -p "$built/libemfor.so.$version" | awk '$1 == "SONAME" { print $2 }')
abi=${soname#libemfor.so.}
if [ -z "$version" ] || [ -z "$abi" ] || [ "$abi" = "$soname" ]; then
    echo "libemfor.sh: no version or soname (version '$version', soname '$soname')" >&2
    exit 1
fi
runtime=libemfor$abi

run=$work/deb/$runtime
dev=$work/deb/libemfor-dev
install -D -m 644 "$built/libemfor.so.$version" "$run$libdir/libemfor.so.$version"
strip --strip-unneeded "$run$libdir/libemfor.so.$version"
ln -s "libemfor.so.$version" "$run$libdir/$soname"
install -D -m 644 LICENSE "$run/usr/share/doc/$runtime/copyright"
install -m 644 "$work/notices/THIRD-PARTY" "$work/notices/COPYRIGHT-rust-std.html" \
    "$run/usr/share/doc/$runtime/"

install -D -m 644 "$work/deb-install/usr/include/emfor/emfor.h" "$dev/usr/include/emfor/emfor.h"
install -D -m 644 "$built/pkgconfig/emfor.pc" "$dev$libdir/pkgconfig/emfor.pc"
ln -s "$soname" "$dev$libdir/libemfor.so"
install -D -m 644 LICENSE "$dev/usr/share/doc/libemfor-dev/copyright"

# The libraries it needs, as dpkg-shlibdeps names them (it wants a
# debian/control to be there).
mkdir -p "$work/shlibdeps/debian"
printf 'Source: emfor\n\nPackage: %s\nArchitecture: any\n' "$runtime" > "$work/shlibdeps/debian/control"
depends=$(cd "$work/shlibdeps" && dpkg-shlibdeps -O "$run$libdir/libemfor.so.$version" \
    | sed -n 's/^shlibs:Depends=//p')
if [ -z "$depends" ]; then
    echo "libemfor.sh: dpkg-shlibdeps found no dependency" >&2
    exit 1
fi

control() { # ROOT PACKAGE SECTION DEPENDS SUMMARY LONG
    mkdir -p "$1/DEBIAN"
    cat > "$1/DEBIAN/control" <<EOF
Package: $2
Source: emfor
Version: $version-1
Architecture: $debarch
Maintainer: emfor maintainers
Installed-Size: $(du -sk --exclude=DEBIAN "$1" | cut -f1)
Depends: $4
Section: $3
Priority: optional
Homepage: https://github.com/embark-systems/emfor
Description: $5
 $6
EOF
    (cd "$1" && find . -type f ! -path './DEBIAN/*' -printf '%P\0' | LC_ALL=C sort -z \
        | xargs -0 md5sum > DEBIAN/md5sums)
}
control "$run" "$runtime" libs "$depends" \
    "emfor client library: look up a healthy backend" \
    "libemfor reads the state store of the emfor daemon on the same host."
echo "libemfor $abi $runtime (>= $version)" > "$run/DEBIAN/shlibs"
echo "activate-noawait ldconfig" > "$run/DEBIAN/triggers"
control "$dev" libemfor-dev libdevel "$runtime (= $version-1), libc6-dev" \
    "emfor client library: files to build against it" \
    "The C header, the linker name and the pkg-config file of libemfor."
for root in "$run" "$dev"; do
    dpkg-deb --root-owner-group --build "$root" \
        "$dist/$(basename "$root")_$version-1_$debarch.deb"
done

# ------------------------------------------------------------------ rpm
install_tree /usr/lib64 "$work/rpm-install"
staging=$work/rpm-staging
built=$work/rpm-install/usr/lib64
install -D -m 755 "$built/libemfor.so.$version" "$staging/usr/lib64/libemfor.so.$version"
strip --strip-unneeded "$staging/usr/lib64/libemfor.so.$version"
ln -s "libemfor.so.$version" "$staging/usr/lib64/$soname"
ln -s "$soname" "$staging/usr/lib64/libemfor.so"
install -D -m 644 "$work/rpm-install/usr/include/emfor/emfor.h" "$staging/usr/include/emfor/emfor.h"
install -D -m 644 "$built/pkgconfig/emfor.pc" "$staging/usr/lib64/pkgconfig/emfor.pc"
for file in LICENSE "$work/notices/THIRD-PARTY" "$work/notices/COPYRIGHT-rust-std.html"; do
    install -D -m 644 "$file" "$staging/usr/share/licenses/libemfor/$(basename "$file")"
done
rpmbuild -bb --quiet \
    --define "_topdir $work/rpmbuild" \
    --define "emfor_version $version" \
    --define "staging $staging" \
    packages/rpm/libemfor.spec
cp "$work"/rpmbuild/RPMS/*/libemfor-*.rpm "$dist/"
