"""Tests of scripts/pypi-usage.py, on saved JSON API answers (no network).

Run: python3 -m unittest scripts/test_pypi_usage.py
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path

_spec = importlib.util.spec_from_file_location("pypi_usage", Path(__file__).with_name("pypi-usage.py"))
pu = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(pu)

MB = 1000**2


def _document(sizes: dict[str, list[int]]) -> dict:
    return {
        "releases": {
            version: [
                {"size": size, "upload_time_iso_8601": f"2027-0{index + 1}-01T00:00:00Z"} for size in files
            ]
            for index, (version, files) in enumerate(sizes.items())
        }
    }


class PypiUsageTests(unittest.TestCase):
    def _run(self, document: dict, *args: str) -> tuple[int, str]:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "release.json"
            path.write_text(json.dumps(document), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = pu.main(["--json", str(path), *args])
        return code, out.getvalue()

    def test_releases_are_oldest_first_and_empty_ones_are_skipped(self) -> None:
        releases = pu.releases_of(_document({"0.1.0": [40 * MB, 40 * MB], "0.2.0": [], "0.3.0": [10 * MB]}))
        self.assertEqual([(r[0], r[2], r[3]) for r in releases], [("0.1.0", 2, 80 * MB), ("0.3.0", 1, 10 * MB)])

    def test_under_the_target_proposes_nothing(self) -> None:
        code, out = self._run(_document({"0.1.0": [80 * MB]}), "--limit-gb", "1")
        self.assertEqual(code, 0)
        self.assertNotIn("delete", out)

    def test_over_the_target_proposes_the_oldest_and_keeps_the_newest(self) -> None:
        document = _document({f"0.{n}.0": [300 * MB] for n in range(1, 6)})  # 1.5 GB
        code, out = self._run(document, "--limit-gb", "1", "--target", "0.8", "--keep", "2")
        self.assertEqual(code, 2)
        proposed = out.split("oldest first:\n")[1].split()
        self.assertEqual(proposed, ["0.1.0", "0.2.0", "0.3.0"])  # leaves 600 MB <= 800 MB
        code, out = self._run(document, "--limit-gb", "1", "--keep", "5")
        self.assertIn("ask PyPI for a larger limit", out)

    def test_an_unreadable_answer_is_an_error(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(pu.main(["--json", "/nonexistent/release.json"]), 1)


if __name__ == "__main__":
    unittest.main()
