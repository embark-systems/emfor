#!/usr/bin/env python3
"""Damage one data page of the store while the daemon is running.

Usage: EMFOR_EXE=/path/to/emfor tools/store-damage-running.py [services] [backends per service]

The start-time check (tools/store-damage-test.py) covers damage that is in the
file when the daemon starts. This measures what it does not cover: the daemon
starts on an intact store, then one data page is overwritten in the file
(the daemon's mapping sees it at once), and the daemon runs EMFOR_TRIAL_SECS
more seconds (default 5; it commits at least once a second). Three kinds of
damage, each applied to every data page in turn: the page zeroed, the page
random, one byte of its first 40 changed. A trial is "survived" when the
daemon is still running at the end and ends 0 on SIGTERM; otherwise it is
"ended by signal N" or "exited, status N". With EMFOR_RESTART=1 a daemon that ended is started again
on the same file, as systemd does after 2 seconds, and the label says how that
start went: "restart set the store aside", "restart kept the store" or
"restart ended by signal N". Needs a release build (LMDB's
assertions are compiled out there). Exits 0 whatever the counts: this
measures, it does not gate.
"""
import collections, os, random, shutil, signal, subprocess, sys, time

EXE = os.environ["EMFOR_EXE"]
W = os.environ.get("EMFOR_WORK", "/tmp/emfor-damage-running")
N = int(sys.argv[1]) if len(sys.argv) > 1 else 150
B = int(sys.argv[2]) if len(sys.argv) > 2 else 2
SECS = float(os.environ.get("EMFOR_TRIAL_SECS", "5"))
STORE = f"{W}/s.mdb"
CFG = f"{W}/c.toml"


def config():
    out = f'[store]\npath = "{STORE}"\nmap_size = "256MiB"\n\n'
    for i in range(N):
        bs = ", ".join(f'"10.0.{(i // 250) % 250}.{i % 250 + 1}:{9000 + j}"' for j in range(B))
        out += f'[services."s{i:05d}.svc.emfor"]\ncheck = "tcp"\nbackends = [{bs}]\ninterval = "60s"\ntimeout = "1s"\n\n'
    return out


def clean():
    for s in ("", "-lock", ".writer", ".corrupt", ".verify"):
        if os.path.exists(STORE + s):
            os.remove(STORE + s)


def start():
    log = open(f"{W}/d.log", "w")
    return subprocess.Popen([EXE, "server", "--config", CFG], stdout=log, stderr=subprocess.STDOUT)


def watch(p, secs):
    """Wait secs or until p ends; stop it with SIGTERM. Returns a label."""
    t1 = time.time()
    while time.time() - t1 < secs and p.poll() is None:
        time.sleep(0.01)
    rc = p.poll()
    if rc is None:
        p.send_signal(signal.SIGTERM)
        try:
            rc = p.wait(60)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
            return "did not stop on SIGTERM"
        return "survived" if rc == 0 else f"SIGTERM status {rc}"
    return f"ended by signal {-rc}" if rc < 0 else f"exited, status {rc}"


def trial(damage):
    """damage(fd) is applied once the daemon has started. Returns a label."""
    clean()
    p = start()
    t0 = time.time()
    while "emfor started" not in open(f"{W}/d.log").read():
        if p.poll() is not None or time.time() - t0 > 30:
            return f"did not start, status {p.poll()}"
        time.sleep(0.01)
    time.sleep(0.3)
    fd = os.open(STORE, os.O_RDWR)
    damage(fd)
    os.close(fd)
    r = watch(p, SECS)
    if os.environ.get("EMFOR_RESTART") == "1" and r.startswith(("ended", "exited")):
        r2 = watch(start(), SECS)
        if r2 == "survived":
            r2 = "set the store aside" if os.path.exists(STORE + ".corrupt") else "kept the store"
        r = f"{r}; restart {r2}"
    return r


shutil.rmtree(W, ignore_errors=True)
os.makedirs(W)
open(CFG, "w").write(config())
assert trial(lambda fd: None) == "survived"
data = open(STORE, "rb").read()
PS = int.from_bytes(data[40:44], "little")
npages = len(data) // PS
print(f"store: {N} services x {B} backends, {len(data)} bytes = {npages} pages of {PS}", flush=True)

res = collections.Counter()
rnd = random.Random(5)
for kind in ("zero page", "random page", "header byte"):
    for pg in range(2, npages):
        if kind == "zero page":
            d = lambda fd, pg=pg: os.pwrite(fd, bytes(PS), pg * PS)
        elif kind == "random page":
            s = rnd.randrange(1 << 30)
            d = lambda fd, pg=pg, s=s: os.pwrite(fd, random.Random(s).randbytes(PS), pg * PS)
        else:
            off, v = rnd.randrange(0, 40), rnd.randrange(1, 256)
            d = lambda fd, pg=pg, off=off, v=v: os.pwrite(fd, bytes([data[pg * PS + off] ^ v]), pg * PS + off)
        r = trial(d)
        res[(kind, r)] += 1
        if r != "survived":
            print(f"  {kind} page {pg}: {r}", flush=True)
print()
for k in sorted(res):
    print(f"{k[0]:12} {k[1]:28} {res[k]}")
