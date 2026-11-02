"""Run test modules in parallel, one process per module.

Artifacts are process-local, so each bootstrap module builds its own; the wall
clock still drops because modules are independent. Each module's output goes to
`<log-dir>/<module>.log`. Run it against a commit from a clean worktree to keep
editing while it runs:

    git worktree add --detach /tmp/jack-verify HEAD
    cd /tmp/jack-verify && python -m tests.run_parallel
"""

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]


def run_module(name, log_directory):
    log = log_directory / f"{name}.log"
    started = time.monotonic()
    with log.open("w") as output:
        status = subprocess.run(
            [sys.executable, "-m", "unittest", f"tests.{name}"],
            cwd=ROOT, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT,
        ).returncode
    return name, status, time.monotonic() - started, log


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("modules", nargs="*", help="test module names; default is every tests/test_*.py")
    parser.add_argument("--jobs", type=int, default=min(8, os.cpu_count() or 1))
    parser.add_argument("--log-dir", type=Path)
    args = parser.parse_args()
    names = args.modules or sorted(path.stem for path in (ROOT / "tests").glob("test_*.py"))
    log_directory = args.log_dir or Path(tempfile.mkdtemp(prefix="jack-tests-"))
    log_directory.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    tests = 0
    failed = []
    with ThreadPoolExecutor(args.jobs) as pool:
        for future in as_completed([pool.submit(run_module, name, log_directory) for name in names]):
            name, status, seconds, log = future.result()
            text = log.read_text()
            ran = re.search(r"^Ran (\d+) tests?", text, re.M)
            tests += int(ran.group(1)) if ran else 0
            print(f"{'ok  ' if status == 0 else 'FAIL'} {seconds:8.1f}s {name}", flush=True)
            if status != 0:
                failed.append(log)
    print(f"{tests} tests in {time.monotonic() - started:.1f}s, logs in {log_directory}")
    for log in failed:
        print(f"failed: {log}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
