"""Process-local builds for immutable bootstrap test inputs."""

from __future__ import annotations

import atexit
from copy import deepcopy
from dataclasses import replace
from pathlib import Path
import sys
import tempfile
import threading
import time

from jack.compiler_driver import CompilationOptions, CompilerDriver


ROOT = Path(__file__).resolve().parents[1]
ENTRY = ROOT / "selfhost/bootstrap/main.jack"
ROOTS = (ROOT / "selfhost", ROOT / "jack")


class BootstrapArtifacts:
    """Builds immutable bootstrap inputs once per process.

    The frontend (loading, comptime evaluation, HIR lowering) does not depend on
    the backend, optimization, debug, or toolchain settings, so each program is
    lowered once and shared by interpreter snapshots and every native build.
    """

    def __init__(self, driver_factory=CompilerDriver):
        self._driver_factory = driver_factory
        self._directory = None
        self._frontends = {}
        self._executables = {}
        self._externs = {}
        self._lock = threading.RLock()

    @staticmethod
    def _extern_key(externs):
        return None if externs is None else tuple(
            (name, id(binding)) for name, binding in sorted(externs.items())
        )

    def _frontend_key(self, entry, options, externs):
        return (
            Path(entry).resolve(),
            tuple(Path(root).resolve() for root in options.module_roots),
            tuple(sorted(options.import_overrides.items())),
            self._extern_key(externs),
        )

    def _key(self, entry, options, externs):
        return (*self._frontend_key(entry, options, externs),
                options.backend, options.optimization, options.debug, options.clang)

    def _driver(self, externs):
        return self._driver_factory(print_handler=None, comptime_externs=externs)

    def _frontend(self, entry, options, externs):
        key = self._frontend_key(entry, options, externs)
        if externs is not None:
            # Retain bindings so their identities stay unique while keyed.
            self._externs[key] = dict(externs)
        if key not in self._frontends:
            started = time.perf_counter()
            self._frontends[key] = self._driver(externs).compile_frontend(Path(entry).resolve(), options)
            print(f"bootstrap frontend: {time.perf_counter() - started:.2f}s",
                  file=sys.stderr, flush=True)
        return self._frontends[key]

    def executable(self, entry=ENTRY, options=None, *, externs=None):
        options = options or CompilationOptions(module_roots=ROOTS)
        if options.save_temps is not None:
            raise ValueError("Saved-artifact tests must own their build directory.")
        key = self._key(entry, options, externs)
        with self._lock:
            if key not in self._executables:
                frontend = self._frontend(entry, options, externs)
                if self._directory is None:
                    self._directory = tempfile.TemporaryDirectory(prefix="jack-bootstrap-tests-")
                output = Path(self._directory.name) / f"bootstrap-{len(self._executables)}"
                started = time.perf_counter()
                driver = self._driver(externs)
                # Lowering consumes its input; the cached frontend stays pristine.
                program = driver.lower_backend_program(deepcopy(frontend))
                self._executables[key] = driver.emit_executable(
                    program, Path(entry).resolve(), replace(options, output=output))
                print(f"bootstrap {options.backend} -O{options.optimization} build: "
                      f"{time.perf_counter() - started:.2f}s", file=sys.stderr, flush=True)
            return self._executables[key]

    def hir(self, entry=ENTRY, options=None, *, externs=None):
        options = options or CompilationOptions(module_roots=ROOTS)
        with self._lock:
            return deepcopy(self._frontend(entry, options, externs).program)

    def close(self):
        with self._lock:
            self._frontends.clear()
            self._executables.clear()
            self._externs.clear()
            if self._directory is not None:
                self._directory.cleanup()
                self._directory = None


artifacts = BootstrapArtifacts()
atexit.register(artifacts.close)
