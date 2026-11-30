#!/bin/sh
# Usage: tests/exabgp/run.sh
# Checks the recipe of docs/manual/14-integrations.md, section "Anycast with
# ExaBGP", with examples/exabgp/emfor-exabgp.sh: a router (BIRD) and two hosts,
# a and b, that run a web server, emfor and ExaBGP and announce the same
# address. The router prefers a. Everything runs in containers on a network of
# its own, which the script removes when it ends; it changes nothing else.
set -eu
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
tag=emfor-exabgp-test
docker build -q -f tests/exabgp/Dockerfile -t "$tag" . >/dev/null
docker run --rm --network none "$tag" sh -c \
    "dpkg-query -W -f '\${Package} \${Version}\n' bird2 exabgp"

name=emfor-exabgp-$$
vip=192.0.2.10
cleanup() {
    docker rm -f "$name-router" "$name-a" "$name-b" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 1' INT TERM

on() { # <router|a|b> <command>
    c=$1
    shift
    docker exec "$name-$c" sh -c "$*"
}
start() { # <router|a|b> <command>: leave it running
    c=$1
    shift
    docker exec -d "$name-$c" sh -c "$*"
}
put() { # <router|a|b> <file>, content on standard input
    # emfor refuses a config that its group or others can write.
    docker exec -i "$name-$1" sh -c "umask 022 && cat > $2"
}

fail() {
    echo "FAIL: $*" >&2
    for c in router a b; do
        echo "--- $c" >&2
        on "$c" 'ip route show 192.0.2.10; tail -n 30 /tmp/*.log' >&2 || true
    done
    exit 1
}

# wait_for <what> <seconds> <command...>
wait_for() {
    what=$1
    left=$(($2 * 2))
    shift 2
    until "$@"; do
        left=$((left - 1))
        [ "$left" -gt 0 ] || fail "$what"
        sleep 0.5
    done
    echo "ok: $what"
}
next_hop() { on router "ip route show $vip/32" | awk '{ print $3 }'; }
route_via() { [ "$(next_hop)" = "$1" ]; }
no_route() { [ -z "$(next_hop)" ]; }
answers() { [ "$(on router "curl -s -m 2 http://$vip/")" = "$1" ]; }
status_is() { # <a|b> <exit status>
    rc=0
    on "$1" 'emfor status --service web.svc.emfor >/dev/null 2>&1' || rc=$?
    [ "$rc" = "$2" ]
}
logged() { # <a|b> <file> <text>
    on "$1" "grep -q -- '$3' $2"
}
gone() { # <a|b> <pid file>
    on "$1" "! kill -0 \$(cat $2) 2>/dev/null"
}

web_start() {
    start "$1" 'echo $$ >/tmp/web.pid; exec python3 -m http.server 80 --directory /www >/tmp/web.log 2>&1'
}
web_stop() {
    on "$1" 'kill $(cat /tmp/web.pid)'
    wait_for "web server of $1 stopped" 10 gone "$1" /tmp/web.pid
}
emfor_start() {
    start "$1" 'echo $$ >/tmp/emfor.pid; exec setpriv --reuid emfor --regid emfor --init-groups emfor server >>/tmp/emfor.log 2>&1'
}
emfor_config() { # <a|b> <backend table entry>
    put "$1" /etc/emfor/emfor.toml <<EOF
[services."web.svc.emfor"]
check = "http"
backends = [ $2 ]
peers = false
EOF
}
# Program and configuration where Debian's unit has them, so that ExaBGP reads
# the package's /etc/exabgp/exabgp.env, which says `ack = true`.
exabgp_start() { # <a|b> [environment]
    start "$1" "echo \$\$ >/tmp/exabgp.pid; exec env ${2:-exabgp_api_ack=false} /usr/sbin/exabgp /etc/exabgp/exabgp.conf >>/tmp/exabgp.log 2>&1"
}
exabgp_stop() {
    on "$1" 'kill $(cat /tmp/exabgp.pid)'
    wait_for "ExaBGP of $1 stopped" 20 gone "$1" /tmp/exabgp.pid
}
# The script that ExaBGP started (its subshells have the same command line,
# but not ExaBGP as their parent).
script_pid() {
    on "$1" 'for p in /proc/[0-9]*; do
        tr "\0" " " <$p/cmdline 2>/dev/null | grep -q "^/bin/sh /usr/local/libexec/emfor-exabgp.sh " || continue
        [ "$(awk "/^PPid:/ { print \$2 }" $p/status 2>/dev/null)" = "$(cat /tmp/exabgp.pid)" ] && echo ${p#/proc/}
    done; true'
}

docker network create "$name" >/dev/null
for c in router a b; do
    docker run -d --name "$name-$c" --hostname "$c" --network "$name" \
        --cap-add NET_ADMIN "$tag" sleep infinity >/dev/null
done
address() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name-$1"; }
router=$(address router)
a=$(address a)
b=$(address b)

put router /tmp/bird.conf <<EOF
log stderr all;
router id $router;
protocol device { }
protocol kernel { ipv4 { import none; export all; }; }
protocol bgp host_a {
  local $router as 65000;
  neighbor $a as 65001;
  hold time 9;
  ipv4 { import filter { bgp_local_pref = 200; accept; }; export none; };
}
protocol bgp host_b {
  local $router as 65000;
  neighbor $b as 65002;
  hold time 9;
  ipv4 { import filter { bgp_local_pref = 100; accept; }; export none; };
}
EOF
start router 'mkdir -p /run/bird && exec bird -f -c /tmp/bird.conf -s /run/bird/bird.ctl >/tmp/bird.log 2>&1'

for c in a b; do
    if [ "$c" = a ]; then own=$a as=65001; else own=$b as=65002; fi
    on "$c" "ip addr add $vip/32 dev lo
        mkdir -p /www && hostname > /www/index.html
        groupadd --system emfor && useradd --system -g emfor emfor
        usermod -g emfor exabgp
        install -d -m 755 /etc/emfor
        install -d -m 755 -o emfor -g emfor /var/lib/emfor"
    emfor_config "$c" '"127.0.0.1:80"'
    put "$c" /etc/exabgp/exabgp.conf <<EOF
process emfor {
    run /usr/local/libexec/emfor-exabgp.sh -s web.svc.emfor -r $vip/32;
    encoder text;
}
neighbor $router {
    router-id $own;
    local-address $own;
    local-as $as;
    peer-as 65000;
    hold-time 9;
    api {
        processes [ emfor ];
    }
}
EOF
    web_start "$c"
    emfor_start "$c"
done

# exabgp_api_ack=false: a process that sends a command gets no answer, though
# the package's exabgp.env asks for one. Without it, it gets "done", which shows
# that this check can see an answer.
on a 'grep -q "^ack = true" /etc/exabgp/exabgp.env' || fail "exabgp.env of the package no longer says ack = true"
put a /tmp/ack.sh <<'EOF'
#!/bin/sh
echo "announce route 192.0.2.99/32 next-hop self"
timeout 5 head -n 1 > /tmp/ack.tmp
mv /tmp/ack.tmp /tmp/ack
sleep 60
EOF
on a "chmod 755 /tmp/ack.sh
    sed 's|run /usr/local/libexec/.*;|run /tmp/ack.sh;|' /etc/exabgp/exabgp.conf > /tmp/exabgp-ack.conf
    cp /etc/exabgp/exabgp.conf /tmp/exabgp.real && cp /tmp/exabgp-ack.conf /etc/exabgp/exabgp.conf"
ack_is() { on a "test -f /tmp/ack && [ \"\$(cat /tmp/ack)\" = '$1' ]"; }
exabgp_start a NOTHING_SET=1
wait_for "ExaBGP answers a command by default" 30 ack_is done
exabgp_stop a
on a 'rm /tmp/ack'
exabgp_start a
wait_for "exabgp_api_ack=false turns the answer off" 30 ack_is ''
exabgp_stop a
on a 'cp /tmp/exabgp.real /etc/exabgp/exabgp.conf'

exabgp_start a
exabgp_start b
wait_for "both healthy: the address goes to a" 90 route_via "$a"
wait_for "a answers on the address" 10 answers a
wait_for "b announces too" 30 logged b /tmp/exabgp.log 'web.svc.emfor: announce '

web_stop a
wait_for "backend of a stops: the address goes to b" 30 route_via "$b"
wait_for "b answers on the address" 10 answers b
web_start a
wait_for "backend of a is back: the address returns to a" 30 route_via "$a"

# The script dies while the service is down and its route is still announced.
pid=$(script_pid a)
on a "kill -STOP $pid"
web_stop a
wait_for "emfor on a says all down" 30 status_is a 1
route_via "$a" || fail "a stopped script withdrew the route"
on a "kill -KILL $pid"
wait_for "the restarted script withdraws the route it never announced" 30 route_via "$b"
web_start a
wait_for "backend of a is back after the restart" 30 route_via "$a"

# The script dies while the service is healthy: the route stays.
pid=$(script_pid a)
on a "kill -KILL $pid"
new_script() { n=$(script_pid a); [ -n "$n" ] && [ "$n" != "$pid" ]; }
wait_for "ExaBGP starts the script again" 20 new_script
for i in 1 2 3 4 5 6 7 8; do
    route_via "$a" || fail "the route left a while the service was healthy"
    sleep 1
done
echo "ok: the route stayed on a"

emfor_config a '{ addr = "127.0.0.1:80", drain = true }'
on a 'kill -HUP $(cat /tmp/emfor.pid)'
wait_for "drain on a: the address goes to b" 30 route_via "$b"
emfor_config a '"127.0.0.1:80"'
on a 'kill -HUP $(cat /tmp/emfor.pid)'
wait_for "drain removed: the address returns to a" 30 route_via "$a"

on a 'kill $(cat /tmp/emfor.pid)'
wait_for "emfor on a stops: the address goes to b" 30 route_via "$b"
emfor_start a
wait_for "emfor on a is back: the address returns to a" 30 route_via "$a"

on a 'kill -KILL $(cat /tmp/emfor.pid)'
wait_for "emfor on a is killed: the address goes to b" 30 route_via "$b"
emfor_start a
wait_for "emfor on a is back after the kill" 30 route_via "$a"

# Which group membership gives the script access to the store depends on how
# ExaBGP is started. As root (above), it changes to the user exabgp itself:
# that user's primary group replaces root's, and the groups that list the user
# as a member are not added. Debian's unit (User=exabgp, Group=exabgp)
# starts it as that user, with the group exabgp and the groups that list the
# user as a member (what initgroups gives); a stand-in does that here, the unit
# and systemd are not run.
put a /tmp/as-unit.py <<'EOF'
import grp, os, pwd, sys
gid = grp.getgrnam("exabgp").gr_gid
os.initgroups("exabgp", gid)
os.setgid(gid)
os.setuid(pwd.getpwnam("exabgp").pw_uid)
os.execvp(sys.argv[1], sys.argv[1:])
EOF
exabgp_as_unit() { # <a>
    start "$1" 'echo $$ >/tmp/exabgp.pid; exec python3 /tmp/as-unit.py env exabgp_api_ack=false /usr/sbin/exabgp /etc/exabgp/exabgp.conf >>/tmp/exabgp.log 2>&1'
}
# access <what> <start function> <yes|no> <usermod arguments>
access() {
    on a "usermod $4 exabgp && : > /tmp/exabgp.log"
    "$2" a
    if [ "$3" = yes ]; then
        wait_for "$1: a announces" 60 route_via "$a"
    else
        wait_for "$1: the script logs why it has no access" 30 \
            logged a /tmp/exabgp.log 'status exit 2.*Permission denied'
        sleep 8
        route_via "$b" || fail "$1: a announced without access to the store"
        echo "ok: $1: a does not announce"
    fi
    exabgp_stop a
    wait_for "ExaBGP of a stopped: the address goes to b" 30 route_via "$b"
}

exabgp_stop a
wait_for "ExaBGP of a stopped: the address goes to b" 30 route_via "$b"
# emfor becomes the primary group only, then a membership only, then both.
access "as root, primary group only" exabgp_start yes '-g emfor'
access "as a unit, primary group only" exabgp_as_unit no '-g emfor'
access "as root, member only" exabgp_start no '-g exabgp -aG emfor'
access "as a unit, member only" exabgp_as_unit yes '-g exabgp -aG emfor'
access "as root, both" exabgp_start yes '-g emfor -aG emfor'
access "as a unit, both" exabgp_as_unit yes '-g emfor -aG emfor'

web_stop b
wait_for "nobody can serve: the address has no route" 30 no_route

echo "PASS"
