# 14. Integrations

[Contents](README.md) · Previous: [13. Security model](13-security.md) · Next: [15. Upgrading](15-upgrading.md)

How to make proxies, monitoring, firewalls and routers follow emfor. Each recipe
lists the test in the repository that exercises it and the versions it names.
**None of these tests was rerun for this manual** unless a recipe says so; the
results below are those the repository's tests and the previous manual report.

All proxy recipes use emfor's DNS server with SRV records
([chapter 10](10-dns.md#srv-records)), so they need `[dns]` in emfor's config.
They have the same limits:

- a proxy sees a change after emfor's checks notice it and the proxy asks
  again (about a second with the settings below);
- when emfor is stopped, DNS gives no answer, and each proxy keeps its last
  list for a while;
- when a service has nothing to offer (every backend drained, or all down
  with `on_all_down = "closed"`), emfor answers SERVFAIL.

## nginx

Open-source nginx 1.27.3 or later can take an upstream from SRV answers:

```nginx
resolver 127.0.0.1:5300 valid=1s ipv6=off;    # emfor's DNS server, asked every second
resolver_timeout 1s;                          # ask again soon after a failed lookup

upstream api {
    zone api 64k;                              # required with `resolve`
    server api.svc.emfor service=http resolve; # asks _http._tcp.api.svc.emfor
}

server {
    listen 80;
    location / { proxy_pass http://api; }
}
```

| | nginx |
| --- | --- |
| Health and drain | Followed within seconds, no reload. Open connections stay open. |
| Priorities (`failover`) | Followed: priority 0 are servers, others `backup`. |
| Weights (`weighted`) | Followed (60 of 80 requests for weights 3:1). |
| SERVFAIL | Keeps its last list; after emfor answers again it follows after `resolver_timeout` (default 30 s, hence the `1s` above). |
| The `stream` module | The same `upstream` works for TCP. |
| Tested by | `tests/nginx/run.sh`, `tests/nginx/stream.sh`; nginx 1.30.6 and 1.31.8. |

Point `resolver` at emfor directly, not at the host resolver.

## HAProxy

```text
resolvers emfor
    nameserver emfor 127.0.0.1:5300
    accepted_payload_size 4096
    hold valid 1s
    resolve_retries 3
    timeout resolve 1s
    timeout retry 1s

backend api
    balance roundrobin
    server-template s 1-4 _http._tcp.api.svc.emfor resolvers emfor resolve-opts allow-dup-ip resolve-prefer ipv4 init-addr none
```

| | HAProxy |
| --- | --- |
| Health and drain | Followed within seconds, no reload. |
| Priorities, weights | **Not used**: `failover` sends to both backends, weights 3:1 give 40:40. Use HAProxy's own `backup` and `weight`. |
| Slots | `1-4` is the most backends it can use; make it larger than the service. |
| emfor stopped | Keeps its servers for the `hold` times. |
| SERVFAIL | Drops the servers after `hold other` (30 s): every request gets 503. |
| TLS to backends | Add `ssl ... sni str(<name>)`; always set `sni`, since the SRV target names are not in a certificate. |
| Name servers | Use one: the emfor on the same host. Two that disagree make the server list change from query to query; when several backends share one IP (one host, several ports), HAProxy 3.4 then also gave 503 for a few requests (a slot with port 0; 6 of 6 runs of 400 requests, and none in 6 runs with a separate IP per backend). One name server is not enough there: with one backend stopped and started every 1.5 s, 7 runs of 100 requests with a shared IP gave 0 to 12 requests of 503 after about 3 s each (6 runs had some); with a separate IP per backend the only failure was 1 request in each of 3 runs, while the backend was down. On FreeBSD 15.1 (HAProxy 3.4.4) the same test with a shared IP gave 14 to 38 requests of 503 in each of 4 runs of 100, and 1 to 2 with a separate IP per backend in each of 4 runs. Sampling `show servers state` during one run showed where the 503s go: slots with no address and port 0 (`s4` always, `s2` while its backend was down) stay in state running, and the log shows `SC--` for them. |
| Tested by | `tests/haproxy/run.sh`, `tests/haproxy/more.sh`; HAProxy 3.4.7 and 2.8.31, and 3.4.4 on FreeBSD 15.1. |

## Caddy

```text
:80 {
    reverse_proxy {
        dynamic srv {
            name _http._tcp.api.svc.emfor
            refresh 1s
            resolvers 127.0.0.1:5300
            grace_period 30s
        }
        transport http {
            resolvers 127.0.0.1:5300
        }
        lb_try_duration 2s
        lb_try_interval 100ms
    }
}
```

The second `resolvers` (under `transport http`) is for the SRV target names
such as `10-0-0-11.api.svc.emfor`, which Caddy dials; without it, Caddy asks
the host resolver, which must then forward the zone. `grace_period` keeps the
last list when a lookup fails. Tested by `tests/caddy/run.sh` with Caddy
2.11.9.

## Prometheus

### Scraping the backends emfor finds

```yaml
scrape_configs:
  - job_name: api
    dns_sd_configs:
      - names: ["_http._tcp.api.svc.emfor"]
        type: SRV
        refresh_interval: 5s
```

`dns_sd_configs` uses the host resolver, which must forward the whole zone
([chapter 10](10-dns.md#forwarding-from-the-host-resolver)). A backend that
fails its checks, or is drained, **stops being a target**: its `up` series
ends instead of going to 0. Use this for "the backends serving now", and keep
a static list to see `up == 0`. Tested by `tests/prometheus/run.sh` with
Prometheus 3.16.0.

### Scraping emfor itself

```yaml
scrape_configs:
  - job_name: emfor
    static_configs:
      - targets: ["127.0.0.1:5301"]
```

[examples/prometheus/emfor-rules.yml](../../examples/prometheus/emfor-rules.yml)
has alerting rules on emfor's metrics: `EmforMetricsDown`,
`EmforServiceAllDown`, `EmforBackendUnhealthy`, `EmforBackendFlapping`,
`EmforBackendCheckErrors`, `EmforBackendNotChecked` and
`EmforStoreCommitFailing`. There is no rule for the store filling up, plugins
or peers; add your own on `emfor_store_used_bytes`, `emfor_plugin_up` and
`emfor_peer_up` if you need them. The rules come with
`promtool` unit tests in `emfor-rules.test.yml`:

```sh
$ promtool check rules examples/prometheus/emfor-rules.yml
$ promtool test rules examples/prometheus/emfor-rules.test.yml
```

## Vector

[Vector](https://vector.dev) can read both of emfor's outputs: the metrics
and the JSON log. [examples/vector/vector.yaml](../../examples/vector/vector.yaml)
has both as one config.

### Metrics

```yaml
sources:
  emfor_metrics:
    type: prometheus_scrape
    endpoints: ["http://127.0.0.1:5301/metrics"]
    scrape_interval_secs: 15
```

Vector does not add `/metrics` to an endpoint, so write the whole path. The
source turns every series into a Vector metric with its labels as tags, for
example `emfor_backend_state` with `service`, `backend` and `state`. From
another host, set `[metrics] listen` and `allow`
([chapter 12](12-operating.md#metrics)); there is no TLS or login.

### The JSON log

```yaml
sources:
  emfor_log:
    type: file
    include: ["/var/log/emfor.log"]

transforms:
  emfor_json:
    type: remap
    inputs: [emfor_log]
    drop_on_error: true
    source: |
      . = parse_json!(.message)
```

This needs `[log] format = "json"` ([chapter 12](12-operating.md#json-lines)).
A line that is not JSON makes `parse_json!` fail, and `drop_on_error: true`
drops it, which is right for the few lines written before emfor has read its
config. Without it Vector passes such a line on unchanged. A state change then arrives as one
event with `event`, `service`, `backend`, `from`, `to`, `reason`, `level` and
`timestamp` at the top level, for example `from` `healthy`, `to` `unhealthy`
and `reason` `Connection refused (os error 111)`. `reason` is `-` when
there is none, and `level` is in capitals. Only these fields are stable
([chapter 12](12-operating.md#json-lines)); `clock_jumped` and the other
lines can change.

Tested by `tests/vector/run.sh` with Vector 0.62.0: a backend that is stopped
shows as a `backend_state_changed` event, and the metrics arrive with their
tags. That test reads the log from a file.

**journald.** With systemd, emfor's log is in the journal and Vector's
`journald` source gives the JSON line in `message`, so the same
`parse_json!(.message)` works
([examples/vector/vector-journald.yaml](../../examples/vector/vector-journald.yaml)).
The source needs a `data_dir` to keep its place in the journal. Tested by
`tests/vector/journald.sh` with Vector 0.62.0: emfor as a systemd unit in a
Debian 13 container, the same event as above.

**FreeBSD.** The log goes to syslog with a prefix before the JSON
([Read the log](#old-network-management-systems-snmp-and-hooks)). Pipe it to
`sed -un 's/^[^{]*{/{/p'`, which cuts everything before the first `{` and drops
the lines that have none, and give the output to Vector's `stdin` source
([examples/vector/vector-stdin.yaml](../../examples/vector/vector-stdin.yaml)).
Vector's `syslog` source reads Unix stream sockets, and syslogd writes
datagrams, so do not point it at syslogd directly. `tests/vector/run.sh` tests
the `sed` and the `stdin` source with prefixed lines on Linux, and the `sed`
line was run on FreeBSD 15.1. **Vector itself was not run on FreeBSD:** the 15.1
arm64 package repository had no Vector package when this was written, so run
Vector on another host or build it yourself.

## pf (FreeBSD)

pf can spread connections over a table with an `rdr` rule;
[examples/pf/emfor-pf-table.sh](../../examples/pf/emfor-pf-table.sh) keeps the
table equal to emfor's SRV answer of lowest priority, once a second:

```text
table <api> persist
rdr pass on $ext_if inet proto tcp from any to $vip port 80 -> <api> port 8000 round-robin
```

```sh
# emfor-pf-table.sh loop api.svc.emfor api
```

- Every backend must use the port of the `rdr` rule.
- Open connections are not cut when a backend leaves the table.
- Weights are not used; `failover` puts only the first backend in.
- On SERVFAIL the table is emptied, and pf drops connections it cannot
  redirect; set `EMPTY` to a local address where nothing listens to make them
  fail fast. When emfor does not answer, the table stays as it is.
- Tested by `tests/pf/run.sh` on FreeBSD 15.1 (by hand, not in CI). IPv6 was
  not run.

## Anycast with ExaBGP

Several hosts hold the same address. Each runs the service, emfor and
[ExaBGP](https://github.com/Exa-Networks/exabgp), and announces the address to
its router with BGP only while its own service is healthy; the routers send the
traffic to one of the hosts that announce it.
[examples/exabgp/emfor-exabgp.sh](../../examples/exabgp/emfor-exabgp.sh) is
the part between the two: ExaBGP runs it as a process, and it asks `emfor
status` once a second.

On each host, put the address on the loopback interface (and make that part of
the network configuration, so that it is there after a reboot), and let emfor
check the service of **this host**:

```sh
# ip addr add 192.0.2.10/32 dev lo
```

```toml
[services."web.svc.emfor"]
check = "http"
backends = ["127.0.0.1:80"]
peers = false
```

`peers = false` keeps the service out of a [peer group](11-peer-groups.md):
`127.0.0.1:80` is another server on every host, so the hosts must not vote on
it.

ExaBGP's configuration, with the router's address and your own AS numbers:

```text
process emfor {
    run /usr/local/libexec/emfor-exabgp.sh -s web.svc.emfor -r 192.0.2.10/32;
    encoder text;
}
neighbor 198.51.100.1 {
    router-id 198.51.100.11;
    local-address 198.51.100.11;
    local-as 65001;
    peer-as 65000;
    hold-time 9;
    api {
        processes [ emfor ];
    }
}
```

Two settings are needed beside it:

- **Turn ExaBGP's answers off** with `exabgp_api_ack=false` in its
  environment, for a systemd unit with `systemctl edit exabgp`:

  ```ini
  [Service]
  Environment=exabgp_api_ack=false
  ```

  By default ExaBGP answers every command with a line on the script's input,
  which the script does not read. In a one-off run with a script that sent
  20,001 commands and read nothing, ExaBGP stopped after 13,105 of them (a pipe
  of 64 KiB holds about that many answers) and the BGP session dropped; with the
  variable it handled all of them. This script sends a command only when the
  state changes, so the fault would show only after a long time.

- **Let ExaBGP read the store**
  ([who can read it](12-operating.md#who-can-read-the-store)), then restart it:

  ```sh
  # usermod -g emfor -aG emfor exabgp
  ```

  Which half counts depends on how ExaBGP is started. Started as root, it
  changes to the user `exabgp` itself: that user's primary group takes the
  place of root's, the supplementary groups it was started with stay, and the
  groups that list the user as a member are not added. Started as that user, as Debian's unit does (`User=exabgp`,
  `Group=exabgp`), it has the groups that list the user as a member, and the
  primary group does not count. Without access the script writes `status exit
  2` with `Permission denied` to ExaBGP's log and never announces.

The script announces the route after 5 polls in a row said healthy, and
withdraws it at the first one that did not: the service is all down (a drained
backend counts as down), the daemon is stale or stopped, or the store cannot be
read. It asks `emfor status` because `emfor lookup` still answers, with exit
status 0, when `on_all_down = "open"` and the backend is down or the daemon is
stopped. When no host is healthy, nobody announces the address and the routers
have no route to it. The script's header lists its options.

### Operating it

- To take a host out, set `drain = true` on its backend and reload emfor
  ([drain](12-operating.md#a-rolling-deploy-with-drain)); remove it to bring
  the host back.
- A reload without a change left the route alone. A restart of emfor can
  withdraw it for a moment: 3 of 8 immediate restarts did, and the traffic
  stayed on the other host for about 5 s.
- Monitor from outside that the routes follow the services, because of the last
  line here:

| The script | Result |
| --- | --- |
| Dies while the service is healthy | ExaBGP starts it again; the route stays. |
| Dies while the service is down | The new run withdraws at its first poll, also a route it did not announce. |
| Dies again and again | ExaBGP gives up and exits, and the route goes with it. |
| Hangs | **The route stays**, whatever happens to the service. ExaBGP does not notice. |

How long it took until the router changed its route, with the default check
settings (`interval` 2 s, `timeout` 1 s, `rise` 2, `fall` 3), measured once or
a few times with an earlier form of the script, on a Docker network with a BIRD
router one hop away:

| Event | Time |
| --- | --- |
| The backend stops | 4.9 to 6.3 s |
| The backend is back | 7.1 to 8.8 s |
| emfor is stopped | 0.8 s |
| emfor is killed (`kill -9`) | 3.2 to 3.5 s |
| `drain = true` and a reload | 0.2 s |
| The drain is removed | 4.1 s |
| ExaBGP is killed (`kill -9`) | 0.01 s |
| The host loses the network (`hold-time 9`, once) | 6.1 s; 15 of 102 requests failed |

A host that disappears is noticed by BGP, not by emfor, so the hold time
decides how long that takes. In those measurements, 3 of 7 runs also had 1 to 4
requests time out (a limit of 0.3 s) some 7 to 13 s after a route came back; the
cause was not found.

Tested by `tests/exabgp/run.sh`, which was run for this manual with ExaBGP
4.2.21 and BIRD 2.0.12 (the Debian 12 packages): two hosts and a router in
containers, a backend that fails, emfor stopped and killed, the script dying
once, drain, and both ways of starting ExaBGP (the systemd unit through a
stand-in that sets the same user and groups). It times nothing, and a script
that dies again and again or hangs was tried only in the earlier measurements.
Real routers, other BGP daemons, several equal paths (ECMP), IPv6, ExaBGP under
systemd and FreeBSD were not tried.

## Nagios, Icinga and other monitoring

### Watching emfor: check_emfor.sh

[examples/nagios/check_emfor.sh](../../examples/nagios/check_emfor.sh) reads
`emfor status --json` (it needs `jq`) and reports in the Nagios plugin
convention:

```console
$ check_emfor.sh -s web.svc.emfor
EMFOR WARNING - web.svc.emfor: 2 of 3 healthy (127.0.0.1:7002 WARNING - slow on 7002) | 'web.svc.emfor_healthy'=2;3;1;0;3
```

| Status | When |
| --- | --- |
| CRITICAL (2) | The daemon is stale or stopped, or fewer than `-c` (default 1) backends are healthy. |
| WARNING (1) | Fewer than `-w` (default: every backend that is not drained) are healthy. |
| UNKNOWN (3) | `emfor` or `jq` cannot run, the store cannot be read, or no such service. |

Drained backends are not counted. The monitoring user needs the same store
access as an application ([chapter 12](12-operating.md#who-can-read-the-store)).

### Using a Nagios plugin as a check

An `exec` check passes the backend in `EMFOR_IP` and `EMFOR_PORT`, not as
arguments. [examples/nagios/emfor-exec.sh](../../examples/nagios/emfor-exec.sh)
turns them into `-H` and `-p` and runs the plugin:

```toml
[services."web.svc.emfor"]
check = "exec"
backends = ["10.0.0.11:80", "10.0.0.12:80"]
interval = "10s"
timeout = "5s"
check_options = { command = ["/usr/local/libexec/emfor-exec.sh", "/usr/local/libexec/nagios/check_http", "-u", "/healthz"] }
```

The plugin's exit status becomes emfor's result: 0 up, 1 (WARNING) and 2
(CRITICAL) down, 3 (UNKNOWN) and others error; the first output line is the
reason. `--warning up` makes WARNING count as up; `--host-flag` and
`--port-flag` change the flags. Both scripts are tested by
`tests/nagios/run.sh` with a stand-in plugin; real Monitoring Plugins, Nagios,
Icinga and Zabbix were not tried.

## Old network management systems: SNMP and hooks

emfor has no SNMP agent or trap sender, and no command that runs when a state
changes. An enterprise OID has to come from IANA, a MIB has to be kept, and
SNMPv3 needs MD5, SHA and AES, which does not fit what [chapter
13](13-security.md#fips) says about the algorithms emfor uses. A hook has to be
told what to do when the command hangs, fails, or runs thousands of times for
one flapping backend. What emfor gives you instead is a stable record of every
change, which a small program can turn into whatever the other system wants.

**Poll `emfor status --json`.** Each backend has its last 20 state changes in
`history` ([chapter 12](12-operating.md#emfor-status)). [examples/snmp/emfor-snmp-trap.sh](../../examples/snmp/emfor-snmp-trap.sh)
remembers the newest change it sent and sends one SNMPv2c trap, with
`snmptrap` from net-snmp, for each newer one. Run it from cron or a systemd
timer, more often than 20 changes can happen:

```console
$ emfor-snmp-trap.sh -H nms.example.net -o 1.3.6.1.4.1.99999.1 -c secret
```

`1.3.6.1.4.1.99999` stands for **your** enterprise number; the trap is `OID.1`
and carries the service, backend, old state, new state and reason as strings
(`OID.2` to `OID.6`). Write the MIB for these yourself. The first run sends
nothing and only records where it is. The manual ran it against net-snmp
5.9.3's `snmptrapd` in a Debian 12 container, with a backend stopped and
started again: one trap for each change, none again on the next run. It has
not sent a trap to a management station of another make. After the daemon
restarts, every backend goes from `unknown` to `healthy` and the script sends
a trap for each of those changes; a receiver has to expect that burst. A
community string is sent in clear text; for SNMPv3 give `snmptrap`
its own options, for example through `snmp.conf`, and change the script's
arguments to match.

**Read the log.** With `[log] format = "json"` ([chapter
12](12-operating.md#json-lines)) a state change is a line with `event` set to
`backend_state_changed`. rsyslog's `omprog`, or a program that reads the journal
(`journalctl -u emfor -o cat -f`), can act on each line as it comes, with no
polling delay. Lines before the config is read are text, so the program has to
skip lines that are not JSON.

On FreeBSD the rc script sends the log to syslog with the tag `emfor`, and a
`syslog.conf` rule can pipe it to a program, one line each:
`daemon.notice	|/usr/local/bin/on-emfor-line` (then `service syslogd
restart`). Every line arrives with a syslog prefix
(`Nov 24 22:38:29 host emfor[3262]: `) before the JSON, so the program has to
cut everything before the first `{`. The manual tried this on FreeBSD 15.1
with `daemon -S -T emfor` running emfor itself with `format = "json"` and a
backend that was stopped and started again: each of the three state changes
arrived as one line with `event`, `service`, `backend`, `from` and `to` at the
top level. The line "config file read" before them was text, as said above.
A stand-in program also sent a line of 3008 bytes through the same rule, and
it arrived whole.

**Let the management station ask.** net-snmp's `snmpd` can expose a command's
output with `extend`; the station then reads it with SNMP GET:

```text
extend emfor-web /usr/local/bin/check_emfor.sh -s web.svc.emfor
```

The result and the output of the command are in `NET-SNMP-EXTEND-MIB`
(`nsExtendResult` and `nsExtendOutput1Line`). `snmpd` runs it as its own user,
which needs the same store access as an application
([chapter 12](12-operating.md#who-can-read-the-store)). The line was run
against `snmpd` 5.9.3 in a Debian 12 container (as root): `nsExtendResult` was
0 with every backend healthy and 2 (CRITICAL) with the only backend stopped.
`snmpd` keeps the output for 5 seconds (`nsExtendCacheTime`), so a change shows
up after that. A plain Debian install has no `NET-SNMP-EXTEND-MIB` file for
names like these (it is in `snmp-mibs-downloader`, in non-free); read the
numeric OIDs `.1.3.6.1.4.1.8072.1.3.2.3.1.4` (result) and `.3.1.1` (first
line of output), followed by the length and the characters of the name.

## Programs that ask for SRV records

Go's `net.LookupSRV("http", "tcp", "api.svc.emfor")` asks
`_http._tcp.api.svc.emfor`, which emfor answers. Such a client gets every
candidate with its port and should try them in priority order. A client that
takes only the first record still spreads out, because the order rotates.
