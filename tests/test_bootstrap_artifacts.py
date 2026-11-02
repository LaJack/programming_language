from dataclasses import replace
from pathlib import Path
import unittest
from unittest.mock import Mock

from jack.compiler_driver import (
    BackendProgram, CompilationOptions, CompilationResult, FrontendProgram,
)
from tests.bootstrap_artifacts import BootstrapArtifacts


class BootstrapArtifactTests(unittest.TestCase):
    def setUp(self):
        self.driver = Mock()
        self.driver.compile_frontend.side_effect = lambda entry, options: (
            FrontendProgram({"nodes": []}))
        self.driver.lower_backend_program.side_effect = lambda frontend: (
            BackendProgram(frontend.program))
        self.driver.emit_executable.side_effect = lambda program, entry, options: (
            CompilationResult(options.output, options.backend))
        self.registry = BootstrapArtifacts(Mock(return_value=self.driver))
        self.addCleanup(self.registry.close)

    def test_lazy_reuse_and_configuration_separation(self):
        self.driver.emit_executable.assert_not_called()
        options = CompilationOptions(module_roots=(Path("selfhost"),))
        first = self.registry.executable(options=options)
        again = self.registry.executable(options=replace(options, output=Path("unused")))
        self.assertIs(first, again)
        for changed in (
            replace(options, backend="other"), replace(options, optimization=2),
            replace(options, debug=True), replace(options, clang="clang-18"),
            replace(options, module_roots=(Path("jack"),)),
            replace(options, import_overrides={"api": "stub"}),
        ):
            self.assertIsNot(first, self.registry.executable(options=changed))
        self.assertEqual(7, self.driver.emit_executable.call_count)
        # Only module roots and import overrides change the frontend.
        self.assertEqual(3, self.driver.compile_frontend.call_count)

    def test_interpreter_and_native_builds_share_one_frontend(self):
        options = CompilationOptions(module_roots=(Path("selfhost"), Path("jack")))
        self.registry.hir(options=options)
        self.registry.executable(options=options)
        self.registry.executable(options=replace(options, backend="other", optimization=2))
        self.assertEqual(1, self.driver.compile_frontend.call_count)
        lowered = [call.args[0] for call in self.driver.lower_backend_program.call_args_list]
        self.assertEqual(2, len(lowered))
        self.assertIsNot(lowered[0], lowered[1])

    def test_hir_snapshots_are_isolated_and_link_options_do_not_rebuild(self):
        first = self.registry.hir()
        first["nodes"].append("changed")
        self.assertEqual({"nodes": []}, self.registry.hir(
            options=CompilationOptions(module_roots=(Path("selfhost"), Path("jack")),
                                       backend="other", optimization=2, debug=True)))
        self.assertEqual(1, self.driver.compile_frontend.call_count)

    def test_failed_build_is_not_cached(self):
        self.driver.emit_executable.side_effect = RuntimeError("build failed")
        for _ in range(2):
            with self.assertRaisesRegex(RuntimeError, "build failed"):
                self.registry.executable()
        self.assertEqual(2, self.driver.emit_executable.call_count)
        self.driver.compile_frontend.side_effect = RuntimeError("frontend failed")
        for _ in range(2):
            with self.assertRaisesRegex(RuntimeError, "frontend failed"):
                self.registry.hir(options=CompilationOptions(module_roots=(Path("jack"),)))
        self.assertEqual(3, self.driver.compile_frontend.call_count)

    def test_extern_identity_and_cleanup(self):
        binding = lambda: None
        first = self.registry.executable(externs={"host": binding})
        self.assertIs(first, self.registry.executable(externs={"host": binding}))
        self.assertIsNot(first, self.registry.executable(externs={"host": lambda: None}))
        directory = first.output_path.parent
        self.registry.close()
        self.assertFalse(directory.exists())

    def test_saved_artifact_builds_require_private_ownership(self):
        with self.assertRaises(ValueError):
            self.registry.executable(options=CompilationOptions(save_temps=Path("artifacts")))
