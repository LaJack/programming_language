"""Stage-0 and bootstrap checking agree on the differential corpus."""

from dataclasses import dataclass
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.cleanup_lowering_pass import CleanupLoweringError
from jack.compile_time_pass import CompileTimeError
from jack.compiler_driver import CompilerDriver
from jack.hir_lowering_pass import HIRLoweringError
from jack.hir_validation_pass import HIRValidationError
from jack.module_loader import ModuleLoadError
from jack.parser import ParseError
from jack.semantic_pass import SemanticError
from tests.bootstrap_artifacts import artifacts
from tests.bootstrap_differential_cases import CASES, Check, Reject


ROOT = Path(__file__).resolve().parents[1]
STAGE0_ERRORS = (ParseError, CompileTimeError, SemanticError, HIRLoweringError,
                 HIRValidationError, CleanupLoweringError, ModuleLoadError)


def stage0_verdict(entry: Path) -> str | None:
    """Return stage 0's static rejection message, or None when it accepts.

    The backend HIR pipeline runs every static stage-0 pass without running
    the program; only comptime code executes, as during compilation.
    """
    try:
        CompilerDriver(print_handler=None).backend_hir(entry)
    except STAGE0_ERRORS as error:
        return str(error)
    return None


@dataclass(frozen=True)
class BootstrapVerdict:
    status: int
    codes: tuple[str, ...]
    pending: tuple[str, ...]
    stderr: str


def bootstrap_verdict(executable: Path, entry: Path) -> BootstrapVerdict:
    result = subprocess.run(
        [str(executable), "--check-types", "--diagnostic-format", "stable",
         "--module-root", str(ROOT / "jack"), str(entry)],
        capture_output=True, text=True, timeout=60,
    )
    records = [line.split("\t") for line in result.stderr.splitlines()]
    return BootstrapVerdict(
        result.returncode,
        tuple(sorted({row[3] for row in records if row[0] == "diagnostic"})),
        tuple(sorted({row[1] for row in records if row[0] == "deferred"})),
        result.stderr,
    )


class BootstrapDifferentialTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.directory = Path(cls.temporary.name)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def entry(self, case):
        path = self.directory / f"{case.name}.jack"
        path.write_text(case.source)
        return path

    def check_stage0(self, case):
        verdict = stage0_verdict(self.entry(case))
        if case.stage0 is None:
            self.assertIsNone(verdict)
        else:
            self.assertIsNotNone(verdict, "stage 0 accepted the program")
            self.assertIn(case.stage0, verdict)

    def check_bootstrap(self, case):
        executable = artifacts.executable().output_path
        verdict = bootstrap_verdict(executable, self.entry(case))
        expected = case.bootstrap
        if isinstance(expected, Reject):
            self.assertEqual(1, verdict.status, verdict.stderr)
            self.assertIn(expected.code, verdict.codes, verdict.stderr)
            return
        self.assertEqual((), verdict.codes, verdict.stderr)
        if expected.pending is None:
            self.assertIn(verdict.status, (0, 3), verdict.stderr)
        else:
            self.assertEqual(expected.pending, verdict.pending, verdict.stderr)
            self.assertEqual(3 if expected.pending else 0, verdict.status, verdict.stderr)

    def test_case_contracts_are_well_formed(self):
        names = [case.name for case in CASES]
        self.assertEqual(len(names), len(set(names)))
        for case in CASES:
            with self.subTest(case=case.name):
                markers = [marker for marker in (case.gap, case.decision, case.divergence) if marker]
                self.assertLessEqual(len(markers), 1)
                # Rejecting a program stage 0 accepts needs an explicit justification.
                if case.stage0 is None and isinstance(case.bootstrap, Reject):
                    self.assertEqual(1, len(markers))
                # Completion despite a stage-0 rejection needs a named later owner;
                # an expected deferral already names its own dependency.
                completes_rejected = (case.stage0 is not None
                                      and isinstance(case.bootstrap, Check)
                                      and case.bootstrap.pending == ()
                                      and case.decision is None)
                self.assertEqual(completes_rejected, case.later_pass is not None)
                if isinstance(case.bootstrap, Check) and case.bootstrap.pending is None:
                    self.assertIsNotNone(case.gap)


def _install(case):
    def stage0(self):
        self.check_stage0(case)

    def bootstrap(self):
        self.check_bootstrap(case)

    if case.gap is not None:
        bootstrap = unittest.expectedFailure(bootstrap)
    elif case.decision is not None:
        bootstrap = unittest.skip(f"awaiting language decision: {case.decision}")(bootstrap)
    setattr(BootstrapDifferentialTests, f"test_stage0_{case.name}", stage0)
    setattr(BootstrapDifferentialTests, f"test_bootstrap_{case.name}", bootstrap)


for _case in CASES:
    _install(_case)


if __name__ == "__main__":
    unittest.main()
