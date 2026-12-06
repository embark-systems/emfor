#!/usr/bin/env python3
"""Damage one data page of a daemon's store at a time and start the daemon.

Usage: EMFOR_EXE=/path/to/emfor tools/store-damage-test.py [services] [backends per service]

Needs a release build: LMDB's assertions are compiled out there, so a damaged
page ends the daemon with SIGSEGV or SIGBUS instead of aborting on an
assertion. Run it through tools/docker-store-damage.sh (Linux, Docker).

Four kinds of damage, each applied to every data page in turn (the two meta
pages are left alone): the whole page zeroed, the whole page random, one byte
of the first 40 (the page header) changed, and everything from the page to the
end of the file zeroed. The daemon runs 3 seconds per trial. A trial is
"ok" when the daemon is still running (it started with the store or moved it
aside and started with a new one) and it ends 0 on SIGTERM. Exits 1 when any
trial ended with a signal or an exit status.

Also times the start of the daemon with an intact store (see TIMING below).
"""
import collections, os, random, shutil, signal, subprocess, sys, time

EXE = os.environ["EMFOR_EXE"]
W = os.environ.get("EMFOR_WORK", "/tmp/emfor-damage")
N = int(sys.argv[1]) if len(sys.argv) > 1 else 150
B = int(sys.argv[2]) if len(sys.argv) > 2 else 2
SECS = float(os.environ.get("EMFOR_TRIAL_SECS", "3"))


def config(path):
    out = f'[store]\npath = "{path}"\nmap_size = "256MiB"\n\n'
    for i in range(N):
        bs = ", ".join(
            f'"10.{i // 62500}.{(i // 250) % 250}.{i % 250 + 1}:{9000 + j}"'
            for j in range(B)
        )
        out += (
            f'[services."s{i:05d}.svc.emfor"]\ncheck = "tcp"\nbackends = [{bs}]\n'
            'interval = "60s"\ntimeout = "1s"\n\n'
        )
    return out


def run_daemon(store, secs, until_started=False):
    """Run the daemon on `store`; returns (died, returncode, log, seconds to
    the "emfor started" line)."""
    os.makedirs(W, exist_ok=True)
    cfg = f"{W}/c.toml"
    with open(cfg, "w") as f:
        f.write(config(store))
    log_path = f"{W}/daemon.log"
    lf = open(log_path, "w")
    t0 = time.time()
    p = subprocess.Popen(
        [EXE, "server", "--config", cfg], stdout=lf, stderr=subprocess.STDOUT, text=True
    )
    started = None
    while time.time() - t0 < secs and p.poll() is None:
        if started is None and "emfor started" in open(log_path).read():
            started = time.time() - t0
            if until_started:
                break
        time.sleep(0.001)
    died = p.poll()
    if died is None:
        p.send_signal(signal.SIGTERM)
        try:
            p.wait(60)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    lf.close()
    return died, p.returncode, open(log_path).read(), started


def clean(store):
    for f in (store, store + "-lock", store + ".writer", store + ".corrupt"):
        if os.path.exists(f):
            os.remove(f)


shutil.rmtree(W, ignore_errors=True)
os.makedirs(W)
good = f"{W}/good.mdb"
clean(good)
died, rc, log, _ = run_daemon(good, 8 + N / 500)
assert died is None and rc == 0, log[-500:]
data = open(good, "rb").read()
# The page size is in the first meta page (MDB_meta.mm_dbs[0].md_pad).
PS = int.from_bytes(data[40:44], "little")
npages = len(data) // PS
print(f"store: {N} services x {B} backends, {len(data)} bytes = {npages} pages of {PS}")

res = collections.Counter()
bad = []
SKIP = os.environ.get("EMFOR_ONLY_TIMING") == "1"


def trial(kind, label, mutate):
    b = bytearray(data)
    mutate(b)
    clean(good)
    with open(good, "wb") as f:
        f.write(b)
    died, rc, log, _ = run_daemon(good, SECS)
    if rc is not None and rc < 0:
        st = f"ended by signal {-rc}"
    elif died is not None:
        st = f"exited early, status {rc}"
    elif os.path.exists(good + ".corrupt"):
        st = "set aside, new store"
    else:
        st = "kept the store"
    res[(kind, st)] += 1
    if st.startswith("ended") or st.startswith("exited"):
        bad.append((kind, label, st, log.strip().splitlines()[-1][:160] if log.strip() else ""))
        keep = os.environ.get("EMFOR_KEEP")
        if keep:
            with open(f"{keep}/bad-{len(bad)}.mdb", "wb") as out:
                out.write(b)
    elif rc != 0:
        bad.append((kind, label, f"SIGTERM status {rc}", ""))


rnd = random.Random(3)
for pg in [] if SKIP else range(2, npages):
    trial("zero page", f"page {pg}", lambda b, pg=pg: b.__setitem__(slice(pg * PS, (pg + 1) * PS), bytes(PS)))
for pg in [] if SKIP else range(2, npages):
    seed = rnd.randrange(1 << 30)
    trial("random page", f"page {pg}", lambda b, pg=pg, s=seed: b.__setitem__(slice(pg * PS, (pg + 1) * PS), random.Random(s).randbytes(PS)))
for pg, _ in [] if SKIP else [(p, r) for r in range(int(os.environ.get("EMFOR_HEADER_REPEAT", "3"))) for p in range(2, npages)]:
    off, v = rnd.randrange(0, 40), rnd.randrange(1, 256)
    trial("header byte", f"page {pg} offset {off}", lambda b, pg=pg, off=off, v=v: b.__setitem__(pg * PS + off, b[pg * PS + off] ^ v))
for k in [] if SKIP else range(2, npages, 4):
    trial("zero to end", f"pages {k}..end", lambda b, k=k: b.__setitem__(slice(k * PS, len(b)), bytes(len(b) - k * PS)))

print()
for k in sorted(res):
    print(f"{k[0]:12} {k[1]:24} {res[k]}")
print(f"\ntrials ended by a signal or an exit status: {len(bad)}")
for x in bad[:10]:
    print("  ", x)

# TIMING: seconds from the process start to the "emfor started" line, for the
# intact store, median of 7 runs. Compare two binaries by running this script
# once with each.
times = []
for _ in range(7):
    clean(good)
    with open(good, "wb") as f:
        f.write(data)
    _, _, _, t = run_daemon(good, 60, until_started=True)
    times.append(t)
times.sort()
print(f"\nstart time with an intact store: median {times[3] * 1000:.0f} ms, min {times[0] * 1000:.0f} ms, max {times[-1] * 1000:.0f} ms")
sys.exit(1 if bad else 0)
