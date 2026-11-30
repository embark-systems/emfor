#!/bin/sh
# Announce an address with BGP only while an emfor service is healthy, for
# anycast. ExaBGP runs this as a process and takes the commands it writes.
# The recipe is docs/manual/14-integrations.md, "Anycast with ExaBGP".
#
#   emfor-exabgp.sh -s SERVICE -r PREFIX [-n NEXTHOP] [-u COUNT] [-i SECONDS]
#                   [-C CONFIG] [-e EMFOR]
#
#   -s SERVICE    the service to follow, for example web.svc.emfor
#   -r PREFIX     the route to announce, for example 192.0.2.10/32
#   -n NEXTHOP    its next hop (default: self)
#   -u COUNT      successful polls in a row before it announces (default: 5)
#   -i SECONDS    time between polls, a whole number (default: 1)
#   -C CONFIG     the emfor config, for `emfor status --config`
#   -e EMFOR      the emfor binary (default: emfor)
#
# It announces after COUNT polls in a row said healthy, and withdraws at the
# first one that did not: the service is all down (a drained backend counts as
# down), the daemon is stale or stopped, or the store cannot be read. It asks
# `emfor status`, not `emfor lookup`: with `on_all_down = "open"`, lookup still
# answers (exit 0) when the backend is down or the daemon is stopped.
#
# Set `exabgp_api_ack=false` in ExaBGP's environment. By default ExaBGP answers
# every command with a line on this script's input, which the script does not
# read; after many commands the pipe fills and ExaBGP stops working.
#
# ExaBGP keeps a route when the process that announced it dies and is started
# again. So a new run sends nothing until it knows: it announces after COUNT
# good polls, and withdraws at the first bad one. ExaBGP does not notice a
# process that is stuck: monitor that the routes follow the service.
#
# Lines about what it does go to standard error. The user that runs it needs
# to read the store (docs/manual/12-operating.md, "Who can read the store").
set -u

emfor=emfor
service=
prefix=
nexthop=self
count=5
interval=1
config=

usage() {
    echo "usage: emfor-exabgp.sh -s SERVICE -r PREFIX [-n NEXTHOP] [-u COUNT] [-i SECONDS] [-C CONFIG] [-e EMFOR]" >&2
    exit 2
}

while getopts 's:r:n:u:i:C:e:' opt; do
    case "$opt" in
        s) service=$OPTARG ;;
        r) prefix=$OPTARG ;;
        n) nexthop=$OPTARG ;;
        u) count=$OPTARG ;;
        i) interval=$OPTARG ;;
        C) config=$OPTARG ;;
        e) emfor=$OPTARG ;;
        *) usage ;;
    esac
done
[ -n "$service" ] && [ -n "$prefix" ] || usage
for number in "$count" "$interval"; do
    case "$number" in
        '' | *[!0-9]* | 0*) usage ;;
    esac
done

log() { echo "emfor-exabgp: $service: $*" >&2; }

poll() {
    if [ -n "$config" ]; then
        "$emfor" status --service "$service" --config "$config"
    else
        "$emfor" status --service "$service"
    fi
}

# unknown: this run has sent nothing, and ExaBGP may still hold a route from
# the run before it.
route=unknown
good=0
last=0
while :; do
    error=$(poll 2>&1 >/dev/null)
    rc=$?
    # One line when the answer changes, with what emfor said about it.
    if [ "$rc" != "$last" ]; then
        log "status exit $rc${error:+: $error}"
        last=$rc
    fi
    if [ "$rc" != 0 ]; then
        good=0
    elif [ "$good" -lt "$count" ]; then
        good=$((good + 1))
    fi
    if [ "$route" != announced ] && [ "$good" -ge "$count" ]; then
        echo "announce route $prefix next-hop $nexthop"
        route=announced
        log "announce $prefix"
    elif [ "$route" != withdrawn ] && [ "$good" = 0 ]; then
        echo "withdraw route $prefix next-hop $nexthop"
        route=withdrawn
        log "withdraw $prefix"
    fi
    sleep "$interval"
done
