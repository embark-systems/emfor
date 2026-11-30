#!/bin/sh
# Test the emfor deb on a Debian or Ubuntu host with systemd. This installs,
# changes, kills and purges emfor on the machine it runs on: use a CI runner or
# a test machine without emfor, never one in service.
#
#   sudo tools/deb-host-test.sh --yes NEW.deb [OLD.deb]
#
# NEW.deb is the package to release; OLD.deb is the one of the previous release
# (see RELEASING.md for how to build it). Without OLD.deb the upgrade checks are
# skipped, and the output says so. The package must match the host's
# architecture. It needs root and apt, with the package's dependencies
# installed or in apt's lists (`apt-get update` is not run here).
#
# It checks that the deb
#   - installs, creates the emfor user and group, and enables and starts the
#     service, which runs as emfor and logs to the journal;
#   - reloads, refuses a config file that others can write (the daemon goes on),
#     restarts, and is started again after a kill;
#   - verifies clean with `dpkg -V`;
#   - is removed (the config, the data and the user stay), installs again, and
#     is purged (the config and the data go, the user stays);
# and, with OLD.deb, that an upgrade
#   - restarts the daemon and keeps the admin's changes to the config file;
#   - keeps the state history across the restart;
# and that a downgrade starts.
#
# At the end the package is purged; the emfor user and group stay. After a
# failed check the machine may be left with the package on it.
set -eu

if [ "${1:-}" != "--yes" ] || [ -z "${2:-}" ] || [ ! -f "${2:-}" ] \
    || { [ -n "${3:-}" ] && [ ! -f "${3:-}" ]; }; then
    echo "usage: sudo tools/deb-host-test.sh --yes NEW.deb [OLD.deb]" >&2
    echo "it installs and purges emfor on this machine" >&2
    exit 2
fi
abs() { (cd "$(dirname "$1")" && echo "$PWD/$(basename "$1")"); }
new=$(abs "$2")
old=
[ -n "${3:-}" ] && old=$(abs "$3")

if [ "$(id -u)" != 0 ]; then
    echo "run it as root" >&2
    exit 2
fi
if [ ! -d /run/systemd/system ]; then
    echo "this host does not run systemd" >&2
    exit 2
fi
if dpkg-query -W emfor >/dev/null 2>&1 || [ -e /etc/emfor ] || [ -e /var/lib/emfor ]; then
    echo "emfor, /etc/emfor or /var/lib/emfor is already here: not touching it" >&2
    exit 2
fi
export DEBIAN_FRONTEND=noninteractive

failed=0
ok() { echo "ok: $*"; }
fail() { echo "FAIL: $*"; failed=1; }
check() { # check DESCRIPTION COMMAND...
    desc=$1; shift
    if "$@" >/dev/null 2>&1; then ok "$desc"; else fail "$desc"; fi
}
active() { [ "$(systemctl is-active emfor)" = active ]; }
wait_active() {
    n=0
    until active; do
        n=$((n + 1))
        [ "$n" -gt 20 ] && return 1
        sleep 0.5
    done
}
# The services' history shows once a check has run; the interval is 1s.
wait_history() {
    n=0
    until emfor status --json 2>/dev/null | grep -q 'probe.svc.emfor'; do
        n=$((n + 1))
        [ "$n" -gt 20 ] && return 1
        sleep 0.5
    done
}
# The time of the oldest state change in the history of the first backend.
first_change() {
    emfor status --json 2>/dev/null | tr -d '\n' | sed 's/.*"history"//' \
        | grep -o '"at": *[0-9]*' | head -1
}
main_pid() { systemctl show -p MainPID --value emfor; }
# The unit stops retrying after five starts in a minute; the test starts it
# more often than that, so it clears the count before each start of its own.
forget_starts() { systemctl reset-failed emfor >/dev/null 2>&1 || :; }
installed() { [ "$(dpkg-query -W -f='${Status}' emfor 2>/dev/null || :)" = "install ok installed" ]; }
owner_mode() { stat -c '%U %a' "$1"; }

write_service() {
    cat > /etc/emfor/conf.d/10-probe.toml <<'EOF'
[services."probe.svc.emfor"]
check = "exec"
interval = "1s"
timeout = "500ms"
backends = ["127.0.0.1:9"]
check_options = { command = ["/bin/true"] }
EOF
    chown root:root /etc/emfor/conf.d/10-probe.toml
    chmod 644 /etc/emfor/conf.d/10-probe.toml
}

echo "== install the new package"
check "apt-get install" apt-get install -y -q "$new"
if ! installed; then
    fail "package is installed"
    exit 1
fi
ok "package is installed"
echo "arch: $(dpkg-query -W -f='${Architecture}' emfor), version: $(dpkg-query -W -f='${Version}' emfor), host: $(uname -m), $(. /etc/os-release && echo "$PRETTY_NAME"), $(systemctl --version | head -1)"
check "emfor group exists" getent group emfor
check "emfor user exists" getent passwd emfor
for dir in /etc/emfor /etc/emfor/conf.d; do
    if [ "$(owner_mode "$dir")" = "root 755" ]; then ok "$dir is root 755"; else fail "$dir is $(owner_mode "$dir"), not root 755"; fi
done
if [ "$(systemctl is-enabled emfor 2>/dev/null || :)" = enabled ]; then ok "the service is enabled"; else fail "the service is enabled"; fi
if wait_active; then ok "the service is active"; else fail "the service is active"; fi
check "check-config passes as the emfor user" runuser -u emfor -- emfor check-config

echo "== run"
write_service
pid=$(main_pid)
check "reload" systemctl reload emfor
if wait_history; then ok "emfor status --json shows the service"; else fail "emfor status --json shows the service"; fi
if [ "$(main_pid)" = "$pid" ]; then ok "the reload keeps the process"; else fail "the reload keeps the process"; fi
if [ "$(ps -o user= -p "$pid" | tr -d ' ')" = emfor ]; then ok "the daemon runs as emfor"; else fail "the daemon runs as emfor"; fi
n=0
until emfor lookup probe.svc.emfor 2>/dev/null | grep -q '127.0.0.1:9' || [ "$n" -gt 20 ]; do n=$((n + 1)); sleep 0.5; done
if [ "$n" -le 20 ]; then ok "emfor lookup answers the backend"; else fail "emfor lookup answers the backend"; fi
if journalctl -u emfor --no-pager | grep -q 'sha256='; then ok "the daemon's log is in the journal"; else fail "the daemon's log is in the journal"; fi

chmod 666 /etc/emfor/conf.d/10-probe.toml
if systemctl reload emfor >/dev/null 2>&1; then fail "a reload with a file others can write is refused"; else ok "a reload with a file others can write is refused"; fi
if active && [ "$(main_pid)" = "$pid" ]; then ok "the daemon goes on after the refused reload"; else fail "the daemon goes on after the refused reload"; fi
chmod 644 /etc/emfor/conf.d/10-probe.toml

forget_starts
check "restart" systemctl restart emfor
if wait_active && [ "$(main_pid)" != "$pid" ]; then ok "a new process after the restart"; else fail "a new process after the restart"; fi
pid=$(main_pid)
kill -9 "$pid"
n=0
until { active && [ "$(main_pid)" != "$pid" ] && [ "$(main_pid)" != 0 ]; } || [ "$n" -gt 30 ]; do n=$((n + 1)); sleep 0.5; done
if [ "$n" -le 30 ]; then ok "systemd starts a killed daemon again"; else fail "systemd starts a killed daemon again"; fi

echo "== dpkg -V"
rm -f /etc/emfor/conf.d/10-probe.toml
verify=$(dpkg -V emfor 2>&1 || :)
if [ -z "$verify" ]; then ok "dpkg -V reports nothing"; else fail "dpkg -V reports: $verify"; fi

echo "== remove, install again, purge"
echo "# changed by the administrator" >> /etc/emfor/emfor.toml
check "apt-get remove" apt-get remove -y -q emfor
if [ ! -e /usr/bin/emfor ] && ! pgrep -x emfor >/dev/null; then ok "the binary and the process are gone"; else fail "the binary and the process are gone"; fi
if grep -q 'changed by the administrator' /etc/emfor/emfor.toml; then ok "the changed config stays"; else fail "the changed config stays"; fi
check "emfor user stays after removal" getent passwd emfor
check "state directory stays after removal" test -d /var/lib/emfor
forget_starts
check "install again" apt-get install -y -q -o Dpkg::Options::=--force-confold "$new"
if wait_active; then ok "active after installing again"; else fail "active after installing again"; fi
if grep -q 'changed by the administrator' /etc/emfor/emfor.toml; then ok "the changed config is kept"; else fail "the changed config is kept"; fi
check "apt-get purge" apt-get purge -y -q emfor
if [ ! -e /etc/emfor/emfor.toml ] && [ ! -e /var/lib/emfor ]; then ok "the config and the data are gone"; else fail "the config and the data are gone"; fi
check "emfor user stays after the purge" getent passwd emfor

if [ -n "$old" ]; then
    echo "== upgrade from the old package"
    rm -rf /etc/emfor
    forget_starts
    check "install the old package" apt-get install -y -q "$old"
    echo "old: $(dpkg-query -W -f='${Version}' emfor)"
    echo "# changed by the administrator" >> /etc/emfor/emfor.toml
    write_service
    forget_starts
    check "restart (old)" systemctl restart emfor
    if wait_active && wait_history; then ok "the old version runs and has history"; else fail "the old version runs and has history"; fi
    pid_before=$(main_pid)
    n=0
    while [ -z "$(first_change)" ] && [ "$n" -lt 20 ]; do n=$((n + 1)); sleep 0.5; done
    change_before=$(first_change)
    if [ -n "$change_before" ]; then ok "the old version recorded a state change ($change_before)"; else fail "the old version recorded a state change"; fi
    # dpkg, not apt-get: the two may carry the same version number.
    forget_starts
    check "upgrade to the new package" dpkg --force-confold -i "$new"
    echo "new: $(dpkg-query -W -f='${Version}' emfor)"
    check "emfor user and group stay" sh -c 'getent passwd emfor && getent group emfor'
    if grep -q 'changed by the administrator' /etc/emfor/emfor.toml; then ok "the administrator's change to emfor.toml stays"; else fail "the administrator's change to emfor.toml stays"; fi
    if wait_active; then ok "active after the upgrade"; else fail "active after the upgrade"; fi
    pid_after=$(main_pid)
    if [ -n "$pid_after" ] && [ "$pid_after" != 0 ] && [ "$pid_before" != "$pid_after" ]; then
        ok "the daemon was restarted by the upgrade (pid $pid_before -> $pid_after)"
    else
        fail "the daemon was restarted by the upgrade (pid $pid_before -> $pid_after)"
    fi
    if wait_history && [ "$(first_change)" = "$change_before" ]; then
        ok "the state history is kept"
    else
        fail "the state history is kept ($change_before -> $(first_change))"
    fi

    echo "== downgrade to the old package"
    forget_starts
    check "downgrade" dpkg --force-confold -i "$old"
    if wait_active; then ok "active after the downgrade"; else fail "active after the downgrade"; fi
    if wait_history; then ok "the old version answers status --json"; else fail "the old version answers status --json"; fi
    check "apt-get purge" apt-get purge -y -q emfor
    rm -rf /etc/emfor
else
    echo "upgrade checks skipped: no OLD.deb given"
fi

if [ "$failed" = 0 ]; then
    echo "all checks passed"
else
    echo "some checks FAILED"
    exit 1
fi
