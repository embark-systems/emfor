#!/usr/bin/env python3
"""Write the license notices of what is linked into emfor and emfor-check.

    tools/third-party-notices.py [--library] [--no-rust-std] [--target TRIPLE]
                                 [--out DIR]

DIR (default packages/notices) gets two files, which the deb and rpm packages
install (packages/build.sh runs this before it makes them):

    THIRD-PARTY               every crates.io crate in the two programs for
                              TRIPLE (default: this machine), its license, and
                              the text of every license, copyright and notice
                              file it ships, also those of the C code it
                              bundles. Equal texts are printed once.
    COPYRIGHT-rust-std.html   the Rust project's own notices for the standard
                              library, from the toolchain that builds.

With --library the two files are about libemfor, the C client library,
instead (packages/libemfor.sh).

With --no-rust-std only THIRD-PARTY is written, and it does not mention the
standard library: for a package that leaves those notices to the package of
the toolchain, as the FreeBSD port does (the COPYRIGHT-library.html of the rust
package there lists no dependency of the standard library).

It reads Cargo.lock and the crates cargo has fetched, with `cargo tree` and
`cargo metadata`, and needs nothing but Python and the toolchain. It stops
with an error when a crate has no license file and NO_LICENSE_FILE does not
name it, or when a file listed below is gone, so that a dependency update
cannot leave something out unnoticed.
"""

import argparse
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROGRAMS = ["emfor-daemon", "emfor-check"]
LIBRARY = ["emfor-client"]  # libemfor, with the feature "capi"

# Crates that publish no license file of their own: the license (which their
# manifest must offer) whose standard text stands in for it.
NO_LICENSE_FILE = {
    "heed": "MIT",
    "heed-traits": "MIT",
    "heed-types": "MIT",
    "keyed_priority_queue": "MIT",
    "lmdb-master-sys": "Apache-2.0",
}

# Notices that are only in the comments at the top of a bundled source file.
SOURCE_HEADERS = {
    "aws-lc-sys": [
        "aws-lc/third_party/jitterentropy/jitterentropy-library/src/jitterentropy-base.c",
    ],
    "lmdb-master-sys": [
        "lmdb/libraries/liblmdb/mdb.c",
        "lmdb/libraries/liblmdb/midl.c",
    ],
}

# License and notice files that must be there (bundled C code): if an update
# moves one, look at where the new version keeps it.
EXPECTED = {
    "aws-lc-sys": ["aws-lc/LICENSE", "aws-lc/third_party/fiat/LICENSE"],
    "lmdb-master-sys": [
        "lmdb/libraries/liblmdb/COPYRIGHT",
        "lmdb/libraries/liblmdb/LICENSE",
    ],
    "ring": ["LICENSE", "third_party/fiat/LICENSE"],
}

# The Jitter Entropy library inside aws-lc is used under the 3-clause BSD
# license (aws-lc/LICENSE says so), but its license file is not published with
# the crate, so the license's text is here.
EXTRA_TEXTS = {
    "aws-lc-sys": [
        (
            "BSD-3-Clause, for the Jitter Entropy library in aws-lc"
            " (copyright notice: see its source header and aws-lc/LICENSE)",
            """\
Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
""",
        ),
    ],
}

NOTICE_NAME = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)([-_.].*)?$", re.I)
LICENSE_NAME = re.compile(r"(licen[cs]e|copying|unlicense)([-_.].*)?$", re.I)
SOURCE_SUFFIXES = (".rs", ".py", ".go", ".c", ".h", ".toml", ".json", ".sh", ".yml")
RULE = "=" * 78


def fail(message):
    sys.exit(f"third-party-notices: {message}")


def run(*command):
    return subprocess.check_output(command, cwd=ROOT, text=True)


def read(path):
    with open(path, "rb") as f:
        data = f.read()
    try:
        text = data.decode("utf-8-sig")
    except UnicodeDecodeError:
        text = data.decode("latin-1")
    return text.replace("\r\n", "\n").rstrip() + "\n"


def linked_crates(target, library):
    """The crates.io packages in the binaries, from cargo metadata."""
    # no-proc-macro: a procedural macro runs in the compiler and is not linked.
    tree = run(
        "cargo", "tree", "--locked", "--target", target,
        *[arg for name in (LIBRARY if library else PROGRAMS) for arg in ("-p", name)],
        *(["--features", "capi"] if library else []),
        "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
    )
    # A line is "name vVERSION", then for some "(path)" or "(*)".
    wanted = {(w[0], w[1][1:]) for w in map(str.split, tree.splitlines()) if w}
    metadata = json.loads(
        run("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target)
    )
    found = {(p["name"], p["version"]): p for p in metadata["packages"]}
    missing = sorted(wanted - found.keys())
    if missing:
        fail(f"cargo metadata does not list {missing}")
    crates = [found[key] for key in sorted(wanted) if found[key]["source"]]
    if not crates:
        fail("cargo tree lists no third-party crate")
    return crates


def header_comment(path):
    """The comments before the first line of code of a C source file."""
    comment = re.match(r"(?:\s*(?:/\*.*?\*/|//[^\n]*\n))+", read(path), re.S)
    if not comment:
        fail(f"no comment at the top of {path}")
    return comment.group(0).strip("\n") + "\n"


def standard_text(license_id, crate, sysroot):
    offered = re.split(r"[\s/()]+", crate["license"] or "")
    if license_id not in offered:
        fail(f"{crate['name']} {crate['version']} does not offer {license_id}: {crate['license']}")
    text = read(os.path.join(sysroot, "share/doc/rust/licenses", f"{license_id}.txt"))
    # The toolchain's MIT text has a placeholder where a copyright line goes:
    # the authors that the crate's manifest names take its place.
    if not crate["authors"]:
        fail(f"{crate['name']} {crate['version']} names no authors for its copyright line")
    return text.replace(
        "Copyright (c) <year> <copyright holders>", f"Copyright (c) {', '.join(crate['authors'])}"
    )


def notices(crate, sysroot):
    """(label, text) for everything to print for one crate."""
    name, directory = crate["name"], os.path.dirname(crate["manifest_path"])
    files = set()
    for parent, _, names in os.walk(directory):
        for file in names:
            if NOTICE_NAME.match(file) and not file.lower().endswith(SOURCE_SUFFIXES):
                files.add(os.path.relpath(os.path.join(parent, file), directory))
    if crate.get("license_file"):
        files.add(os.path.normpath(crate["license_file"]))
    gone = [f for f in EXPECTED.get(name, []) if f not in files]
    if gone:
        fail(f"{name} {crate['version']} no longer has {gone}")
    out = [(file, read(os.path.join(directory, file))) for file in sorted(files)]
    own = crate.get("license_file") or any(
        os.sep not in file and LICENSE_NAME.match(file) for file in files
    )
    if not own:
        if name not in NO_LICENSE_FILE:
            fail(
                f"{name} {crate['version']} ({crate['license']}) publishes no license file;"
                " add it to NO_LICENSE_FILE after looking at the crate"
            )
        license_id = NO_LICENSE_FILE[name]
        out.append(
            (
                f"{license_id}, standard text (the crate publishes no license file)",
                standard_text(license_id, crate, sysroot),
            )
        )
    for file in SOURCE_HEADERS.get(name, []):
        path = os.path.join(directory, file)
        if not os.path.isfile(path):
            fail(f"{name} {crate['version']} no longer has {file}")
        out.append((f"comment at the top of {file}", header_comment(path)))
    out.extend(EXTRA_TEXTS.get(name, []))
    return out


def third_party(crates, target, sysroot, library, rust_std):
    if library:
        intro = [
            "Third-party software in libemfor",
            "",
            "libemfor is distributed under the BSD-2-Clause license. The library also",
            f"contains the {len(crates)} crates listed here, some of which bundle C code,",
            "among them LMDB (OpenLDAP Public License). Each keeps its own",
            "license. The license, copyright and notice files they publish follow the",
            "list; a text that several of them share is printed once.",
            f"Built for {target}.",
        ]
        std_in = "library"
    else:
        intro = [
            "Third-party software in emfor and emfor-check",
            "",
            "emfor is distributed under the BSD-2-Clause license. The programs also",
            f"contain the {len(crates)} crates listed here, some of which bundle C code,",
            "among them LMDB (OpenLDAP Public License) and AWS-LC. Each keeps its own",
            "license. The license, copyright and notice files they publish follow the",
            "list; a text that several of them share is printed once.",
            f"Built for {target}.",
        ]
        std_in = "programs"
    if rust_std:
        intro += [
            f"The Rust standard library is in the {std_in} too: its notices are in",
            "COPYRIGHT-rust-std.html, next to this file.",
        ]
    lines = [
        *intro,
        "",
        RULE,
        "Crates",
        RULE,
        "",
    ]
    texts = {}  # text -> labels of the files that carry it, in first-seen order
    for crate in crates:
        lines.append(f"{crate['name']} {crate['version']}")
        lines.append(f"    license: {crate['license'] or 'see its license file'}")
        if crate["authors"]:
            lines.append(f"    authors: {', '.join(crate['authors'])}")
        if crate["repository"]:
            lines.append(f"    source:  {crate['repository']}")
        for label, text in notices(crate, sysroot):
            texts.setdefault(text, []).append(f"{crate['name']} {crate['version']}: {label}")
    for text, labels in texts.items():
        lines += ["", RULE, *labels, RULE, "", text.rstrip("\n")]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--library", action="store_true", help="the notices of libemfor")
    parser.add_argument(
        "--no-rust-std", action="store_true", help="leave out the Rust standard library's notices"
    )
    parser.add_argument("--target", help="target triple (default: this machine's)")
    parser.add_argument("--out", default=os.path.join(ROOT, "packages", "notices"))
    args = parser.parse_args()
    target = args.target or re.search(r"^host: (\S+)$", run("rustc", "-vV"), re.M).group(1)
    sysroot = run("rustc", "--print", "sysroot").strip()

    std = None if args.no_rust_std else os.path.join(sysroot, "share/doc/rust/COPYRIGHT-library.html")
    if std and not os.path.isfile(std):
        fail(f"{std} is not there: it comes with the rustc component of the toolchain")
    crates = linked_crates(target, args.library)
    text = third_party(crates, target, sysroot, args.library, std is not None)

    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "THIRD-PARTY"), "w", encoding="utf-8") as f:
        f.write(text)
    if std:
        with open(std, "rb") as source, open(os.path.join(args.out, "COPYRIGHT-rust-std.html"), "wb") as f:
            f.write(source.read())
    print(f"third-party-notices: {len(crates)} crates for {target} -> {args.out}")


if __name__ == "__main__":
    main()
