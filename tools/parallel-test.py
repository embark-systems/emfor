#!/usr/bin/env python3
"""cargo test --workspace --all-features, with the test binaries and the
doctests running at the same time instead of one binary after another. The
gate of tools/docker-test.sh runs it; to run it alone:

    tools/docker-test.sh 'python3 tools/parallel-test.py'

CI runs it too. Arguments go to every cargo command it runs (CI adds --locked);
with -p it tests those packages in place of the whole workspace.

It builds with cargo, lets cargo "run" every test binary through a runner that
only writes down the command, the directory and the environment, and then
starts them itself. It prints one line per binary, then the whole output of
each one that failed, then the totals. The exit status is 1 if anything failed.
EMFOR_TEST_JOBS sets how many run at once (default: the number of CPUs).
"""

import concurrent.futures as futures
import json
import os
import re
import subprocess
import sys
import tempfile
import time

RESULT = re.compile(
    r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", re.M
)
# Seconds each job took last time, to start the long ones first.
TIMES = "target/parallel-test-times.json"


def cargo_test(arguments):
    """The cargo test command this run stands in for."""
    packages = {"-p", "--package"} & set(arguments)
    selection = [] if packages else ["--workspace"]
    return ["cargo", "test", *selection, "--all-features", *arguments]


def record(queue, argv):
    """The cargo runner: write down how cargo wants a test binary run."""
    number = len(os.listdir(queue))
    with open(os.path.join(queue, f"{number:04}.json"), "w") as f:
        json.dump({"argv": argv, "cwd": os.getcwd(), "env": dict(os.environ)}, f)


def test_binaries(queue, command):
    """Every test binary that command would run, as cargo would run it."""
    runner = [sys.executable, os.path.abspath(__file__), "--record", queue]
    done = subprocess.run(
        command
        # Everything but the doctests, which do not go through a runner alike.
        + ["--lib", "--bins", "--tests"]
        + ["--config", f"target.'cfg(unix)'.runner={json.dumps(runner)}"],
        capture_output=True,
        text=True,
        errors="replace",
    )
    if done.returncode:
        sys.exit(done.stdout + done.stderr)
    jobs = []
    for name in sorted(os.listdir(queue)):
        with open(os.path.join(queue, name)) as f:
            job = json.load(f)
        package = os.path.relpath(job["cwd"])
        target = os.path.basename(job["argv"][0]).rsplit("-", 1)[0]
        job["name"] = f"{package}:{target}"
        jobs.append(job)
    if not jobs:
        sys.exit("parallel-test: cargo handed no test binary to the runner")
    return jobs


def run(job):
    """Run one job. Its output goes to a file: a process that a test leaves
    behind would keep a pipe open and make us wait for it."""
    start = time.monotonic()
    with open(job["log"], "w+b") as log:
        status = subprocess.run(
            job["argv"],
            cwd=job["cwd"],
            env=job["env"],
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
        ).returncode
        log.seek(0)
        output = log.read().decode(errors="replace")
    results = RESULT.findall(output)
    # A binary ends with its own summary; anything before it is output of a
    # process a test started. The doctests print one summary per crate.
    if not job.get("doctests"):
        results = results[-1:]
    counts = [sum(int(r[i]) for r in results) for i in range(3)]
    # Exit status 0 without a summary means the tests did not run to the end.
    failed = status != 0 or not results
    return time.monotonic() - start, status, failed, counts, output


def report_slow(running):
    for job in running:
        print(f"still running: {job['name']}", flush=True)
        with open(job["log"], errors="replace") as log:
            for line in log:
                if "has been running for over" in line:
                    print(f"  {line.rstrip()}", flush=True)


def main():
    os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
    start = time.monotonic()
    command = cargo_test(sys.argv[1:])
    # The same targets as plain cargo test, so the examples are built too.
    status = subprocess.run(command + ["--no-run"]).returncode
    if status:
        return 1
    try:
        with open(TIMES) as f:
            times = json.load(f)
    except (OSError, ValueError):
        times = {}
    workers = int(os.environ.get("EMFOR_TEST_JOBS") or 0) or os.cpu_count()

    with tempfile.TemporaryDirectory() as scratch:
        queue = os.path.join(scratch, "queue")
        os.mkdir(queue)
        jobs = test_binaries(queue, command)
        binaries = len(jobs)
        jobs.append(
            {
                "name": "doctests",
                "doctests": True,
                "argv": command + ["--doc"],
                "cwd": os.getcwd(),
                "env": dict(os.environ),
            }
        )
        for number, job in enumerate(jobs):
            job["log"] = os.path.join(scratch, f"{number:04}.log")
            open(job["log"], "w").close()
        # Longest first; a job without a recorded time counts as long.
        jobs.sort(key=lambda j: times.get(j["name"], float("inf")), reverse=True)

        totals = [0, 0, 0]
        failures = []
        with futures.ThreadPoolExecutor(workers) as pool:
            pending = {pool.submit(run, job): job for job in jobs}
            while pending:
                done, _ = futures.wait(
                    pending, timeout=60, return_when=futures.FIRST_COMPLETED
                )
                if not done:
                    report_slow([j for f, j in pending.items() if f.running()])
                for future in done:
                    job = pending.pop(future)
                    seconds, status, failed, counts, output = future.result()
                    times[job["name"]] = round(seconds, 2)
                    totals = [a + b for a, b in zip(totals, counts)]
                    if failed:
                        failures.append((job["name"], status, output))
                    print(
                        f"{'FAILED' if failed else 'ok':6} {seconds:7.2f}s "
                        f"{job['name']}: {counts[0]} passed, {counts[1]} failed, "
                        f"{counts[2]} ignored",
                        flush=True,
                    )

    try:
        with open(TIMES, "w") as f:
            json.dump(times, f)
    except OSError:
        pass
    for name, status, output in failures:
        print(f"\n---- {name} (exit status {status}) ----\n{output}")
    print(
        f"\nparallel-test result: {totals[0]} passed; {totals[1]} failed; "
        f"{totals[2]} ignored; {binaries} test binaries and the doctests, "
        f"{workers} at once, {time.monotonic() - start:.1f}s"
    )
    if failures:
        print("failed: " + ", ".join(name for name, _, _ in failures))
        return 1
    return 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--record"]:
        record(sys.argv[2], sys.argv[3:])
    else:
        sys.exit(main())
