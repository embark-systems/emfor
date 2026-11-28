#!/bin/sh
# Bring a Dependabot cargo pull request into this checkout and regenerate the
# FreeBSD port's crate list, which Dependabot cannot do: the test
# freebsd_port_lists_the_locked_crates fails until it is done.
#   tools/dependabot-apply.sh 13   apply pull request 13, then regenerate
#   tools/dependabot-apply.sh      only regenerate the list from Cargo.lock
# It changes files only: no commit, no push, nothing on GitHub. A pull request
# number needs gh. fuzz/Cargo.lock changes only when the pull request changes
# it; see .github/dependabot.yml for when to update it by hand.
set -eu
cd "$(dirname "$0")/.."
list=packages/freebsd/Makefile.crates

usage() {
    echo "usage: tools/dependabot-apply.sh [PR-NUMBER]" >&2
    exit 2
}
die() {
    echo "dependabot-apply: $*" >&2
    exit 1
}

[ $# -le 1 ] || usage
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ $# -eq 1 ]; then
    pr=$1
    case $pr in
        '' | *[!0-9]*) usage ;;
    esac
    author=$(gh pr view "$pr" --json author --jq .author.login)
    [ "$author" = app/dependabot ] \
        || die "pull request $pr is not from Dependabot (author: $author)"
    gh pr diff "$pr" --name-only >"$tmp/files"
    while read -r f; do
        case $f in
            Cargo.lock | Cargo.toml | */Cargo.lock | */Cargo.toml) ;;
            *) die "pull request $pr changes $f, not only cargo files" ;;
        esac
        git diff --quiet HEAD -- "$f" \
            || die "$f has uncommitted changes: commit or restore them first"
    done <"$tmp/files"
    git diff --quiet HEAD -- "$list" \
        || die "$list has uncommitted changes: commit or restore them first"
    gh pr diff "$pr" >"$tmp/diff"
    git apply "$tmp/diff" \
        || die "the diff of pull request $pr does not apply to this checkout"
fi

# The same list as in packages/freebsd/README.md: every crate of Cargo.lock
# that comes from a registry.
awk '/^name = /{n=$3} /^version = /{v=$3}
     /^source = "registry\+/{gsub(/"/,"",n); gsub(/"/,"",v); print n"-"v}' Cargo.lock |
    awk 'NR==1{printf "CARGO_CRATES=\t%s", $0; next}
         {printf " \\\n\t\t%s", $0} END{print ""}' >"$tmp/list"
grep -q '^CARGO_CRATES=' "$tmp/list" || die "no crates found in Cargo.lock"
cat "$tmp/list" >"$list"

git --no-pager diff --stat HEAD -- '*Cargo.lock' '*Cargo.toml' "$list"
echo "Next: tools/docker-test.sh"
