"""Run programs that must end in a fatal error (D22).

The bootstrap declares its invariant, bounds and storage errors fatal (E7):
a rejected handle, a malformed tree or a failed allocation ends the program
with a report instead of an error a caller can catch. A test that checks such
a rejection runs one probe per program run, since the report ends it, and
reads from the report the error and the function where it became fatal: the
interpreter's `EvaluationError`, or a native program's standard error before
it aborts.
"""

from __future__ import annotations

import io
import re
import signal
import subprocess
import unittest
from contextlib import redirect_stdout
from pathlib import Path

from jack.interpreter import EvaluationError, Interpreter
from jack.runtime_externs import default_runtime_externs
from tests.bootstrap_interpreter_runner import run_hir_isolated

_SITE = r'\S+:\d+:\d+ in (?:function "([^"]+)"|(top-level code))'
INTERPRETED_REPORT = re.compile(rf'^Fatal error "(\w+)" at {_SITE}\.$')
NATIVE_REPORT = re.compile(rf'^fatal error: (\w+) at {_SITE}$')


def _rejection(test: unittest.TestCase, pattern: re.Pattern, report: str) -> tuple[str, str]:
    match = pattern.match(report)
    test.assertIsNotNone(match, report)
    return match.group(1), match.group(2) or match.group(3)


def interpreted_fatal_error(
    test: unittest.TestCase, program, arguments: list[str], externs=None
) -> tuple[str, str]:
    """Run `program` in the interpreter; return the error of its fatal report
    and the function where it became fatal. What it printed is discarded."""
    with test.assertRaises(EvaluationError) as raised:
        with redirect_stdout(io.StringIO()):
            Interpreter(externs=externs or default_runtime_externs()).eval_hir_program(
                program, arguments)
    return _rejection(test, INTERPRETED_REPORT, str(raised.exception))


def isolated_fatal_error(
    test: unittest.TestCase, program, arguments: list[str], **options
) -> tuple[str, str]:
    """Like `interpreted_fatal_error`, in a forked interpreter with a bounded
    lifetime (`run_hir_isolated`)."""
    status, _, report = run_hir_isolated(program, arguments, **options)
    test.assertIsNone(status, f'the probe ended with status {status}')
    return _rejection(test, INTERPRETED_REPORT, report)


def native_fatal_error(
    test: unittest.TestCase, executable: Path, arguments: list[str]
) -> tuple[str, str]:
    """Run a native program; return the error of its fatal report and the
    function where it became fatal."""
    result = subprocess.run(
        [str(executable), *arguments], capture_output=True, text=True, timeout=20
    )
    test.assertEqual(-signal.SIGABRT, result.returncode, result.stderr)
    return _rejection(test, NATIVE_REPORT, result.stderr.strip())
