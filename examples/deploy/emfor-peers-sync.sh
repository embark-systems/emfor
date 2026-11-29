#!/bin/sh
# Set the members of this host's peer group from a list, for a group whose
# hosts come and go (an autoscaling group, a managed instance group).
# The recipe is docs/manual/11-peer-groups.md, "Members from a cloud API".
#
#   some-command-that-lists-the-hosts | emfor-peers-sync.sh FILE
#
# Standard input is one member address per line, as emfor writes it in
# [peers] members: IPv4:port or [IPv6]:port, this host included. FILE is a
# conf.d file of this host that holds only the [peers] members, for example
# /etc/emfor/conf.d/50-peers.toml; the rest of [peers] (listen, secret_file)
# stays in the main file, and no other file may set members, because the
# last file that sets it replaces the list.
#
# The script changes nothing when the list is the one FILE already holds (it
# only reloads again if a reload is pending, see below), or when it is not
# a list it will write: fewer than 2 or more than 64 addresses (an empty
# answer of the cloud API is the usual cause: keep the old group), or a line
# that is not an address. Otherwise it writes the new
# list to FILE.new, moves it over FILE, runs emfor check-config, puts the old
# FILE back (or removes the new one when there was none) if check-config
# refuses, and only then reloads emfor. check-config also refuses a list
# that does not contain this host's own listen address.
#
# If the reload fails, or the script is stopped before it, FILE keeps the new
# list and FILE.reload-pending stays next to it (emfor does not read that
# file). A later run that finds the list unchanged then checks the config and
# reloads again, so a timer keeps trying until it works.
#
# Run as root on the host that runs emfor; check-config runs as the daemon's
# user, so that a plugin the config declares does not run as root.
# Environment:
#   EMFOR_USER     the user emfor runs as (default "emfor")
#   EMFOR_RELOAD   how to reload (default "systemctl reload emfor", or
#                  "service emfor reload" where there is no systemctl, as on
#                  FreeBSD)
#   EMFOR_CONFIG   the config file, passed as --config to emfor (default: the
#                  path built into emfor)
# Run it from one timer or one cron job per host, not from two at once.
set -eu

die() { echo "emfor-peers-sync: $*" >&2; exit 1; }
if [ -n "${EMFOR_RELOAD:-}" ]; then
    reload=$EMFOR_RELOAD
elif command -v systemctl >/dev/null 2>&1; then
    reload="systemctl reload emfor"
else
    reload="service emfor reload"
fi

# check-config starts the plugins the config declares, so it runs as the
# daemon's user (as the service does, and as the FreeBSD rc script does), not
# as root: a plugin would otherwise run as root, outside the service's sandbox.
daemon_user=${EMFOR_USER:-emfor}
check_config() {
    set -- check-config
    if [ -n "${EMFOR_CONFIG:-}" ]; then set -- check-config --config "$EMFOR_CONFIG"; fi
    if [ "$(id -u)" -ne 0 ] || [ "$daemon_user" = root ]; then
        emfor "$@"
    elif command -v runuser >/dev/null 2>&1; then
        runuser -u "$daemon_user" -- emfor "$@"
    else
        line=
        for a in emfor "$@"; do
            line="$line '$(printf '%s' "$a" | sed "s/'/'\\\\''/g")'"
        done
        su -m "$daemon_user" -c "$line"
    fi
}

file=${1:?FILE}
case "$file" in *.toml) ;; *) die "$file does not end in .toml, so emfor would not read it" ;; esac

# Sorted, so that the same hosts always give the same file and no reload.
list=$(grep -v '^[[:space:]]*$' | sort -u || true)
[ -n "$list" ] || die "no addresses on standard input; $file is unchanged"

# Only addresses go into the file: the list can come from tags or names that
# other people can set, and a quote or a line feed in it would be TOML.
bad=$(printf '%s\n' "$list" |
    grep -Ev '^([0-9]{1,3}(\.[0-9]{1,3}){3}|\[[0-9A-Fa-f:.]+\]):[0-9]{1,5}$' || true)
[ -z "$bad" ] || die "not an address: $(printf '%s' "$bad" | head -n 1); $file is unchanged"
n=$(printf '%s\n' "$list" | wc -l | tr -d ' ')
[ "$n" -ge 2 ] && [ "$n" -le 64 ] || die "$n addresses, emfor takes 2 to 64; $file is unchanged"

# FILE.reload-pending is there from before FILE changes until a reload
# succeeds, so that it stays when the script is stopped in between.
pending=$file.reload-pending
reload_emfor() {
    sh -c "$reload" || die "the reload failed ($reload). $file has the new list, but emfor may not have applied it; the next run reloads again"
    rm -f "$pending"
}

{
    echo "# Written by emfor-peers-sync.sh; the next run replaces it."
    echo "[peers]"
    echo "members = ["
    printf '%s\n' "$list" | sed 's/.*/  "&",/'
    echo "]"
} > "$file.new"
chmod 644 "$file.new"
if [ -f "$file" ] && cmp -s "$file" "$file.new"; then
    rm -f "$file.new"
    [ -f "$pending" ] || exit 0
    check_config >/dev/null || die "check-config refuses the config, so emfor is not reloaded; the reload of $file is still pending"
    reload_emfor
    exit 0
fi
# A file that does not end in .toml is not read by emfor, so the temporary
# files are never loaded.
if [ -f "$file" ]; then cp -p "$file" "$file.old"; fi
was_pending=
if [ -f "$pending" ]; then was_pending=yes; fi
: > "$pending"
mv "$file.new" "$file"
if ! check_config >/dev/null; then
    if [ -f "$file.old" ]; then mv "$file.old" "$file"; else rm -f "$file"; fi
    # The old FILE is back: a reload is pending only if it was before.
    [ -n "$was_pending" ] || rm -f "$pending"
    die "check-config refuses the new list; $file is as it was"
fi
rm -f "$file.old"
reload_emfor
