"""Survey stage-0 test programs for bootstrap checking disagreements.

Runs the stage-0 unit tests while recording every single-file program that the
stage-0 semantic pipeline accepts or rejects, then checks each recorded program
with bootstrap `--check-types`. Disagreements are candidates for
`tests/bootstrap_differential_cases.py`; each must be classified by hand as a
bootstrap gap, a rule owned by a later pass, or a language decision.

    .venv/bin/python -m tests.survey_bootstrap_differential report.json
    .venv/bin/python -m tests.survey_bootstrap_differential report.json \
        --executable path/to/jack-bootstrap

The survey is an investigation tool, not a test. Harvested rejections carry the
verdict stage 0 reached under its own test's configuration, such as registered
comptime externs. Harvested acceptances only passed the semantic pass, so they
are re-checked through every static stage-0 pass with the default
configuration. Multi-file programs are skipped because they cannot be replayed
from one source.
"""

import argparse
import collections
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import jack.compile_time_pass as compile_time_pass
import jack.parser as parser_module
import jack.semantic_pass as semantic_pass


ROOT = Path(__file__).resolve().parents[1]
STD = (ROOT / "jack" / "std").resolve()
EXCLUDED = ("bootstrap", "symbolic", "lsp", "cli", "program_entry")


class Recorder:
    """Attributes each validation to the user sources lexed since the last one."""

    def __init__(self):
        self.records = []
        self.sources = []
        self.test = None

    def install(self):
        recorder = self
        lexer_init = parser_module.Lexer.__init__

        def recording_lexer_init(lexer, source, source_path=None, *args, **kwargs):
            if source_path is None or STD not in Path(source_path).resolve().parents:
                recorder.sources.append(source)
            return lexer_init(lexer, source, source_path, *args, **kwargs)

        parser_module.Lexer.__init__ = recording_lexer_init
        self._wrap(semantic_pass.SemanticPass, "validate", final=True)
        self._wrap(compile_time_pass.CompileTimePass, "apply", final=False)

    def _wrap(self, owner, name, final):
        original = getattr(owner, name)
        recorder = self

        def wrapper(*args, **kwargs):
            try:
                result = original(*args, **kwargs)
            except (semantic_pass.SemanticError, compile_time_pass.CompileTimeError) as error:
                recorder._record(str(error))
                raise
            if final:
                recorder._record(None)
            return result
        setattr(owner, name, wrapper)

    def _record(self, message):
        sources, self.sources = self.sources, []
        if sources and all(source == sources[0] for source in sources):
            self.records.append({"test": self.test, "source": sources[0], "stage0": message})


def harvest():
    recorder = Recorder()
    recorder.install()

    class Result(unittest.TextTestResult):
        def startTest(self, test):
            recorder.test, recorder.sources = test.id(), []
            super().startTest(test)

    names = sorted(f"tests.{path.stem}" for path in (ROOT / "tests").glob("test_*.py")
                   if not any(part in path.stem for part in EXCLUDED))
    suite = unittest.defaultTestLoader.loadTestsFromNames(names)
    unittest.TextTestRunner(resultclass=Result, verbosity=0, stream=sys.stderr).run(suite)
    unique = {}
    for record in recorder.records:
        unique.setdefault((record["source"], record["stage0"] is None), record)
    return list(unique.values())


def compare(records, executable):
    from tests.test_bootstrap_differential import stage0_verdict
    with tempfile.TemporaryDirectory() as directory:
        for index, record in enumerate(records):
            entry = Path(directory) / f"case{index}.jack"
            entry.write_text(record["source"])
            if record["stage0"] is None:
                # The harvest sees the semantic pass; later static passes may still reject.
                record["stage0"] = stage0_verdict(entry)
            result = subprocess.run(
                [str(executable), "--check-types", "--diagnostic-format", "stable",
                 "--module-root", str(ROOT / "jack"), str(entry)],
                capture_output=True, text=True, timeout=60,
            )
            rows = [line.split("\t") for line in result.stderr.splitlines()]
            record["bootstrap_status"] = result.returncode
            record["bootstrap_codes"] = sorted({row[3] for row in rows if row[0] == "diagnostic"})
            record["bootstrap_pending"] = sorted({row[1] for row in rows if row[0] == "deferred"})
            accepted = record["stage0"] is None
            record["disagreement"] = (result.returncode == 1) == accepted
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("report", type=Path)
    parser.add_argument("--executable", type=Path)
    args = parser.parse_args()
    executable = args.executable
    if executable is None:
        from tests.bootstrap_artifacts import artifacts
        executable = artifacts.executable().output_path
    records = compare(harvest(), executable)
    args.report.write_text(json.dumps(records, indent=1))
    counts = collections.Counter(
        ("accepted" if record["stage0"] is None else "rejected", record["bootstrap_status"])
        for record in records)
    for (verdict, status), count in sorted(counts.items()):
        print(f"stage 0 {verdict}, bootstrap status {status}: {count}")
    for record in records:
        if record["disagreement"]:
            stage0 = record["stage0"].splitlines()[0][:100] if record["stage0"] else "accepted"
            print(f"{record['bootstrap_status']} {record['test']}\n    stage 0: {stage0}\n"
                  f"    bootstrap: {','.join(record['bootstrap_codes']) or '-'}"
                  f" pending={','.join(record['bootstrap_pending']) or '-'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
