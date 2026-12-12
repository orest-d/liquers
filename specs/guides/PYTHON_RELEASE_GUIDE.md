---
title: Python Release Guide
kind: guide
audience: internal
area: [py, build]
reviewed: 2026-12-07
---
# Python Release Guide

How to set up, test and publish a release of `liquers-py` to PyPI, with a GitHub release carrying
the same files, and how to keep the project within PyPI's storage limit. Each part ends in a
checklist to work through in order. The pipeline itself is `.github/workflows/liquers-py-release.yml`;
its contract is `reference/PYTHON_INTEGRATION.md` §12, and `guides/GITHUB_ACTIONS_GUIDE.md` §1 lists
it among the other workflows.

## 1. How a release works

One version number, one tag, one workflow run:

- **The version** lives in one place: `version` under `[workspace.package]` in the root
  `Cargo.toml`. Every crate inherits it, `liquers_core::VERSION` is compiled from it, and maturin
  takes the Python package's version from it (`dynamic = ["version"]` in
  `liquers-py/pyproject.toml`). Cargo's pre-release form becomes PEP 440 in the wheel:
  `0.2.0-rc.1` is `0.2.0rc1`, `-alpha.N` is `aN`, `-beta.N` is `bN`. `Cargo.lock` is not committed;
  the workflow resolves one for all artifacts.
- **The tag** is `liquers-py-v<version>`, exactly the workspace version (`liquers-py-v0.1.0`,
  `liquers-py-v0.2.0-rc.1`). The `lock` job refuses a tag that differs.
- **The scope** says which wheels are built: `full` (fifteen: Linux x86_64 and aarch64, macOS
  arm64, Windows x86_64 and arm64, each `cp314-abi3`, `cp314t`, `cp315t`) or `windows` (two:
  Windows x86_64 and arm64, `cp314-abi3`). Both also build the sdist. A manual run takes the scope
  from its `scope` input, a tag push from the repository variable `LIQUERS_PY_RELEASE_SCOPE`, and
  with neither it is `full`. `scripts/check-wheel.py` defines the scopes.
- **The run**, on the tag: `lock` → `notices` → `sdist` and the scope's `wheels` → `dist` (exactly
  the scope's files) → `test` (each wheel in a fresh venv on its own runner) and `test-sdist` →
  `github-release` (a GitHub release with every file and generated notes) and `testpypi` (upload,
  then a check that TestPyPI holds the very files built) → **`pypi`, which waits for your approval**
  → `pypi-usage` (storage report).

What cannot be undone:

| Step | Why |
|---|---|
| Approving `pypi` | Users can install it at once. A file name on PyPI can never be uploaded again, even after the file is deleted. |
| Uploading to TestPyPI | The same rule holds there: a rebuilt file of the same version is refused, so a fix after TestPyPI needs a new version. |
| Publishing a narrow release | PyPI refuses new files for a release older than 14 days (since July 2026), so a version published Windows-only gets its other wheels only as a new version. |

Everything before TestPyPI, and the tag and GitHub release themselves, can be deleted and redone.

## 2. Initial setup (once)

PyPI and TestPyPI are separate sites with separate accounts. Trusted publishing lets the workflow
upload with a short-lived token GitHub issues for the run, so no password or API token is stored
anywhere. Until the first upload the project does not exist on either site, so you register a
*pending* publisher, which turns into a normal one when the first release creates the project.

**Checklist A: initial setup**

- [ ] Create an account on [pypi.org](https://pypi.org/account/register/) and turn on two-factor
      authentication (required to publish). Note the recovery codes.
- [ ] Create a separate account on [test.pypi.org](https://test.pypi.org/account/register/), also
      with two-factor authentication.
- [ ] Check the name is still free: `https://pypi.org/project/liquers-py/` answers "Not Found".
- [ ] On PyPI, Account settings → Publishing
      ([pypi.org/manage/account/publishing](https://pypi.org/manage/account/publishing/)) → add a
      pending publisher, GitHub tab:
  - PyPI project name `liquers-py`
  - Owner `orest-d`
  - Repository name `liquers`
  - Workflow name `liquers-py-release.yml`
  - Environment name `pypi`
- [ ] The same on TestPyPI
      ([test.pypi.org/manage/account/publishing](https://test.pypi.org/manage/account/publishing/)),
      with environment name `testpypi`.
- [ ] On GitHub, repository Settings → Environments → New environment `testpypi`. No reviewers, no
      secrets.
- [ ] New environment `pypi`:
  - Required reviewers: yourself (and anyone else allowed to release). Leave "Prevent
    self-review" off if you are the only reviewer.
  - Deployment branches and tags: "Selected branches and tags", add a **tag** rule
    `liquers-py-v*`. Only a run on a release tag can then use the environment.
- [ ] Optionally give `testpypi` the same tag rule.
- [ ] Settings → Secrets and variables → Actions → Variables tab → New repository variable
      `LIQUERS_PY_RELEASE_SCOPE`, value `windows` or `full` (it can be changed before each release;
      without it a tag builds `full`).
- [ ] Settings → Actions → General → Workflow permissions: either setting works (the jobs ask for
      what they need), but "Allow GitHub Actions to create and approve pull requests" is not
      needed.
- [ ] Dry run (Checklist B, first two items) to see the whole pipeline pass before any tag.

## 3. Test deployment

Two levels. A **dry run** builds and tests everything and publishes nothing. A **release candidate**
goes through the real publishing path to TestPyPI and stops before PyPI; you then install it from
TestPyPI on a real machine.

**Checklist B: test deployment**

- [ ] Dry run: GitHub → Actions → liquers-py-release → Run workflow, branch `main`, scope as
      planned, `publish` unchecked.
- [ ] The run is green: two (or fifteen) `wheel` jobs, the same number of `test` jobs, `check the
      release set`, `test the sdist`; the publishing jobs show as skipped. The run's summary names
      the scope.
- [ ] Release candidate: set the version to a candidate of the release, e.g. `0.1.0-rc.1`, in the
      root `Cargo.toml` (`[workspace.package] version`), in a pull request; merge it to `main`.
- [ ] Set `LIQUERS_PY_RELEASE_SCOPE` to the scope you want to test.
- [ ] Tag the merge commit and push the tag:

  ```bash
  git checkout main && git pull
  git tag -a liquers-py-v0.1.0-rc.1 -m "liquers-py 0.1.0-rc.1"
  git push origin liquers-py-v0.1.0-rc.1
  ```
- [ ] Watch the run (Actions → liquers-py-release, the run named after the tag). `github-release`
      creates a GitHub *pre-release* with the files; `testpypi` uploads and compares.
- [ ] `https://test.pypi.org/project/liquers-py/0.1.0rc1/#files` lists every file of the scope plus
      the sdist.
- [ ] On each platform of the scope, in a fresh virtual environment:

  ```powershell
  py -3.14 -m venv v                             # Windows; elsewhere python3.14 -m venv v
  v\Scripts\python -m pip install --index-url https://test.pypi.org/simple/ `
      --extra-index-url https://pypi.org/simple/ "liquers-py[all]==0.1.0rc1"
  v\Scripts\python -c "import liquers as lq; print(lq.__version__); print(lq.evaluate('commands_doc')[:10])"
  ```

  (On Linux and macOS the interpreter is `v/bin/python` and the line continuation is `\`.)

  `--extra-index-url` lets pip fetch the extras (polars, pillow) from the real PyPI. `pip
  install` needs `==0.1.0rc1` (or `--pre`) because pip skips pre-releases otherwise. The output is
  `0.1.0rc1` and `# Commands`.
- [ ] Decide on the `pypi` job, which is waiting: **Reject** it to keep the candidate off PyPI, or
      approve it to publish the candidate as a PyPI pre-release (pip installs it only when asked
      for by version or with `--pre`).
- [ ] If something is wrong, fix it on `main`, raise the candidate number (`-rc.2`), and tag again.
      The rejected candidate's GitHub pre-release and tag can stay, or be deleted (§5).

## 4. Production deployment

**Checklist C: production release**

- [ ] `main` is green and holds everything the release should carry.
- [ ] Set the release version in the root `Cargo.toml`, `[workspace.package] version` (e.g.
      `0.1.0`, or `0.2.0` after it), in a pull request; merge it. Nothing else holds a version.
      (The first release is `0.1.0`, the version already there.)
- [ ] Set `LIQUERS_PY_RELEASE_SCOPE` (`windows` or `full`). Remember the 14-day rule (§1): a version
      shipped `windows` stays Windows-only.
- [ ] Optionally run Checklist B with an `-rc.N` first.
- [ ] Tag the commit on `main` and push the tag:

  ```bash
  git checkout main && git pull
  git tag -a liquers-py-v0.1.0 -m "liquers-py 0.1.0"
  git push origin liquers-py-v0.1.0
  ```
- [ ] The run's `lock` job passes (the tag matches the version) and its summary names the expected
      scope. If the scope is wrong, cancel the run, then start the workflow by hand on the tag
      (Run workflow → "Use workflow from" → Tags → the tag) with the right `scope` and `publish`
      checked; it publishes like a tag push, behind the same approval.
- [ ] Wheels, tests and the release-set check pass. A job that failed for an outside reason
      (runner, network) can be re-run with "Re-run failed jobs" in the same run.
- [ ] `github-release`: the release `liquers-py-v0.1.0` exists under Releases with every wheel and the
      sdist attached and generated notes. Edit its text if you want highlights (the files stay).
- [ ] `testpypi`: passed, so TestPyPI holds exactly the built files. Optionally install from
      TestPyPI as in Checklist B.
- [ ] Approve `pypi`: the run's page shows "Review deployments" → tick `pypi` → Approve and deploy.
- [ ] Check `https://pypi.org/project/liquers-py/0.1.0/#files`: the scope's wheels and the sdist.
- [ ] Install from PyPI on each platform of the scope, in a fresh virtual environment:

  ```powershell
  py -3.14 -m venv v
  v\Scripts\python -m pip install "liquers-py[all]==0.1.0"
  v\Scripts\python -c "import liquers as lq; print(lq.__version__)"
  ```
- [ ] `pypi-usage` (the last job) reports the project's storage; act on a warning with §5.
- [ ] Afterwards: record the release where it is tracked (close `PY-NO-PUBLISHED-WHEELS` after the
      first one; update `liquers-py/README.md` "Installing" if the scope differs from what it says),
      and bump the version on `main` toward the next release when you start on it.

## 5. Storage, removing releases, and undoing a step

PyPI keeps every uploaded file. A project may hold 10 GB in all, and a file may be 100 MB. A `full`
release is about 600 MB (fifteen wheels of about 40 MB), a `windows` one about 80 MB, so the limit
holds about sixteen full releases. **Yanking frees nothing**: a yanked release stays stored, and is
only skipped by installs that do not pin it.

There is no API that an upload token or trusted publishing may call to delete, so no workflow
deletes. `scripts/pypi-usage.py` tells you what to delete; an owner deletes in the web interface.

**Checklist D: reducing the size hosted on PyPI**

- [ ] See where you stand: `python3 scripts/pypi-usage.py` (or the `pypi-usage` job's summary).
      It lists every release with its size and the total against 10 GB, and above 80% names the
      oldest releases to delete, never the newest five (`--keep`, `--target`, `--limit-gb` change
      that; `--index https://test.pypi.org` checks TestPyPI).
- [ ] Choose what goes. Prefer old pre-releases (`rc`, `a`, `b`) and superseded patch releases.
      Deleting a version breaks every install pinned to it, and its file names can never be used
      again; a version that only needs to stop being installed should be yanked instead.
- [ ] Delete on PyPI: Your projects → `liquers-py` → Manage → Releases → the release's Options →
      Delete, type the version to confirm. To drop only some files of a release (e.g. the
      free-threaded wheels of an old version), open the release → Options on a file → Delete.
- [ ] Do the same on TestPyPI, which has its own limit and keeps every candidate.
- [ ] Re-run `scripts/pypi-usage.py` to confirm.
- [ ] Make future releases smaller where it fits: the `windows` scope, fewer builds in the `full`
      scope (`SCOPES` in `scripts/check-wheel.py`), or fewer default features in the wheel (polars is
      about 40% of a wheel's size, the desktop window about 20%).
- [ ] If the project needs more room, request it: github.com/pypi/support → New issue → "Limit
      Request" (file size or project size), naming the project and why.

Third-party tools such as `pypi-cleanup` delete by logging in to the web interface with your
password and a TOTP code; the workflow does not use them, because they would need those secrets in
CI. Run one by hand if bulk deletion is ever needed.

**Undoing a step before PyPI.** A wrong tag, before the `pypi` job is approved:

```bash
git push --delete origin liquers-py-v0.1.0     # the remote tag
git tag -d liquers-py-v0.1.0                   # the local one
```

then delete the GitHub release (Releases → the release → Delete) and reject or cancel the waiting
`pypi` job. If `testpypi` already uploaded, the files under that version are fixed on TestPyPI: a
rebuild of the same version would differ from them and fail the comparison, so tag the fix with a
new version.

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-07 | Created: how a release works, initial setup, test deployment, production release, storage and removing releases, as checklists. | `PY-NO-PUBLISHED-WHEELS` (restricted first release, release scopes) |
