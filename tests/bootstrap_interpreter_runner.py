"""Run the bootstrap HIR interpreter with a bounded, isolated lifetime."""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import io
import multiprocessing
import multiprocessing.connection
import sys
import time
import traceback

from jack.interpreter import EvaluationError, Interpreter, JackFatalError
from jack.runtime_externs import default_runtime_externs


def _run_child(connection, program, arguments, externs):
    stdout, stderr = io.StringIO(), io.StringIO()
    try:
        with redirect_stdout(stdout), redirect_stderr(stderr):
            status = Interpreter(
                externs=default_runtime_externs() if externs is None else externs
            ).eval_hir_program(program, arguments)
        connection.send(("ok", status, stdout.getvalue(), stderr.getvalue()))
    except EvaluationError as error:
        if isinstance(error.__cause__, JackFatalError):
            # A fatal error ends the program with its report (D22): no status,
            # and the report where a native program writes it.
            connection.send(("ok", None, stdout.getvalue(), str(error)))
        else:
            connection.send(("error", traceback.format_exc()))
    except BaseException:
        connection.send(("error", traceback.format_exc()))
    finally:
        connection.close()


class _Run:
    """One forked interpreter. The fork owns a private copy of the program."""

    def __init__(self, context, program, arguments, timeout, label, externs):
        self.arguments, self.timeout, self.label = arguments, timeout, label
        self.receiver, sender = context.Pipe(duplex=False)
        self.process = context.Process(
            target=_run_child, args=(sender, program, arguments, externs),
        )
        self.started = time.perf_counter()
        self.process.start()
        sender.close()

    def name(self):
        return self.label or self.arguments

    def expired(self):
        return time.perf_counter() - self.started >= self.timeout

    def kill(self):
        self.process.kill()
        self.process.join()
        self.receiver.close()

    def finish(self):
        try:
            try:
                result = self.receiver.recv()
            except EOFError as error:
                raise AssertionError(
                    f"interpreter exited without a result: {self.name()}"
                ) from error
            self.process.join(5)
            if self.process.is_alive():
                self.process.kill()
                self.process.join()
                raise AssertionError(
                    f"interpreter did not exit after reporting: {self.name()}"
                )
            if result[0] != "ok":
                raise AssertionError(f"interpreter failed: {self.name()}\n{result[1]}")
            if self.label is not None:
                print(
                    f"interpreter {self.label}: {time.perf_counter() - self.started:.2f}s",
                    file=sys.stderr, flush=True,
                )
            return result[1:]
        finally:
            self.receiver.close()


def run_hir_isolated_all(program, argument_lists, *, timeout=180, label=None, externs=None, workers=4):
    """Interpret one shared program for each argument list, returning results in order.

    Runs at most `workers` forks at once, so a run's `timeout` covers only that run.
    """
    context = multiprocessing.get_context("fork")
    pending = list(enumerate(argument_lists))
    pending.reverse()
    running = {}
    results = [None] * len(argument_lists)
    try:
        while pending or running:
            while pending and len(running) < workers:
                index, arguments = pending.pop()
                run = _Run(context, program, arguments, timeout, label, externs)
                running[run.receiver] = (index, run)
            ready = multiprocessing.connection.wait(list(running), 1)
            for receiver in ready:
                index, run = running.pop(receiver)
                results[index] = run.finish()
            for receiver, (_, run) in list(running.items()):
                if run.expired():
                    del running[receiver]
                    run.kill()
                    raise AssertionError(
                        f"interpreter timed out after {timeout}s: {run.name()}"
                    )
    finally:
        for _, run in running.values():
            run.kill()
    return results


def run_hir_isolated(program, arguments, *, timeout=180, label=None, externs=None):
    return run_hir_isolated_all(
        program, [arguments], timeout=timeout, label=label, externs=externs,
    )[0]
