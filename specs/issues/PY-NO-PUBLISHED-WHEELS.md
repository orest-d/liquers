---
id: PY-NO-PUBLISHED-WHEELS
kind: feature
title: liquers-py has no published wheels, so installing it needs a Rust toolchain and a long build
status: in_progress
priority: P2
complexity: L
area: [py, build]
design: liquers-py-package
created: 2026-11-01
github:
---
## Problem

liquers-py is installed only from source: `maturin develop` or `pip install ./liquers-py`, which
needs Rust 1.95 or newer and builds `liquers-lib` with polars, a cold build of several minutes and
several gigabytes. No workflow builds wheels (`.github/workflows/` has the test loops only), the
distribution `liquers-py` is not on PyPI (checked 2026-11-01: `https://pypi.org/pypi/liquers-py/json`
answers 404), and nothing tests installing the package into a clean environment.
`PYTHON_INTEGRATION.md` §8 lists "no published wheel" as a limitation.

## Impact

A Python user who does not build Rust cannot use liquers at all, and nothing checks that a built
package installs, carries its metadata, or runs the README quick-start. This is the guide's
`PACKAGE` feature (`LANGUAGE-INTEGRATION_GUIDE.md` §PACKAGE), selected for M5.

## Expected behaviour

Wheels for the claimed platforms are built by GitHub Actions with `maturin`, installed into a
clean environment and exercised (`PACKAGE01`-`PACKAGE07`), with the version locked to the core and
optional extras for polars, Pillow and pyarrow. Design: `specs/design/liquers-py-package/`.

## Discovery

Filed 2026-11-01 when the M5 design folders were created. Weak overlap: `PY-PYPY-SUPPORT-UNVERIFIED`
(PyPy is a claimed interpreter; whether wheels are built for it is a question of this design).

## Progress

2026-11-01: `design/liquers-py-package/` (PR #240) built the release pipeline
(`.github/workflows/liquers-py-release.yml`): fifteen wheels and an sdist, each wheel tested in a
fresh venv and checked for linked libraries, then TestPyPI, then PyPI behind the protected `pypi`
environment. Nothing is published yet. 2026-11-02: the first full run passed on PR #240
(commit cd4dd02): fifteen wheels, the release-set check, every wheel's tests on its own runner
(Windows arm64 with `clang-cl` and the 3.15t wheels among them) and the sdist. This closes when the
first release (`liquers-py-v0.1.0`) is on PyPI, which needs Orest: the trusted publishers registered on TestPyPI and PyPI, the tag, and
his approval of the `pypi` job. Contract: `reference/PYTHON_INTEGRATION.md` §12.

2026-12-07: Orest asked for a first release restricted to Windows x86_64 and arm64 and CPython 3.14,
while keeping the full set available. The workflow now builds a release scope, `full` (the fifteen
wheels) or `windows` (the two Windows `cp314-abi3` wheels), defined in `scripts/check-wheel.py` and
chosen per run (manual input `scope`, else the variable `LIQUERS_PY_RELEASE_SCOPE`); a manual run on
a tag publishes only with `publish` checked; `scripts/pypi-usage.py` (and the `pypi-usage` job after
each release) reports storage against PyPI's 10 GB limit and names old releases to delete, which is
manual in PyPI's web interface. When the first release ships with `windows`, the user guide's
`docs/guides/python/02-installing.md` (wheels on every platform) is ahead of PyPI until a `full`
release follows.
