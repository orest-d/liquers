# liquers-py

Python bindings for Liquers, built with [PyO3](https://pyo3.rs) and [maturin](https://www.maturin.rs).

How to use it is [`specs/guides/PYTHON_GUIDE.md`](https://github.com/orest-d/liquers/blob/main/specs/guides/PYTHON_GUIDE.md):
configuring an environment, registering commands, running queries, values and errors. How it is
built on the Rust crates is
[`specs/reference/PYTHON_INTEGRATION.md`](https://github.com/orest-d/liquers/blob/main/specs/reference/PYTHON_INTEGRATION.md).

Licensed under the GNU Affero General Public License, version 3 or (at your option) any later
version (`AGPL-3.0-or-later`), like every Liquers crate. The wheel also carries
`THIRD-PARTY-NOTICES.html`, the licenses of the Rust crates compiled into it.

## Installing

```bash
pip install liquers-py                 # the package, imported as `liquers`
pip install 'liquers-py[all]'          # with every optional Python package
```

No release is on PyPI yet (`PY-NO-PUBLISHED-WHEELS`); until then build from source as in
"Building and testing" below. From the first release (`liquers-py-v0.1.0`) on:

**Wheels** are built for CPython 3.14 and later, on Linux x86_64 and aarch64 (manylinux_2_28),
macOS arm64, and Windows x86_64 and arm64: one `cp314-abi3` wheel for every GIL-enabled CPython
from 3.14, and `cp314t` / `cp315t` wheels for the free-threaded builds. A release may carry fewer:
one built with the `windows` scope (see "Releasing") has only the two Windows `cp314-abi3` wheels,
and every other platform installs from the source distribution. Everything else installs
from the source distribution, which needs a Rust toolchain (1.95 or newer) and a C compiler: CPython
3.10-3.13, PyPy 3.11+, macOS x86_64 and musllinux. `pip install --only-binary :all: liquers-py`
refuses that fallback. Every wheel carries the egui backend, so `ui.run()` can open the desktop
window (about 8 MB of the wheel); a source build with `--no-default-features --features
extension-module` leaves it out.

**Extras** install the Python packages an optional feature needs. `lq.require(extra)` imports them
or says what is missing:

| Extra | Installs | Needed for |
|---|---|---|
| `polars` | polars | DataFrames as `polars.DataFrame` |
| `images` | pillow | images as PIL images |
| `arrow` | pyarrow | `RecordView.to_arrow()` / `from_arrow()` |
| `pandas` | pyarrow, pandas | `RecordView.to_pandas()` / `from_pandas()` |
| `all` | all of the above | |

pyarrow has no wheel for Windows arm64, so `arrow` and `pandas` are left out there, and polars has
none for a free-threaded interpreter; `lq.require` reports either as not available on that
platform.

**Quick start.**

<!-- quickstart -->
```python
import liquers as lq

@lq.first_command
def hello() -> str:
    return "world"

@lq.command
def greet(text: str, greeting: str = "Hello") -> str:
    return f"{greeting}, {text}!"

print(lq.evaluate("hello/greet-Hi"))
```
<!-- /quickstart -->

prints

<!-- quickstart-output -->
```text
Hi, world!
```
<!-- /quickstart-output -->

`lq.__version__` is the Liquers version (PEP 440 form), the same as `Environment().liquers_version`.

## Using it

The distribution is named `liquers-py`; the package it installs is imported as `liquers`:

```python
import liquers as lq

@lq.first_command
def hello() -> str:
    return "hello"

@lq.command
def repeat(text: str, count: int = 2) -> str:
    """Repeat the input text."""
    return text * count

assert lq.evaluate("hello/repeat-3") == "hellohellohello"
```

`lq.command` registers a function whose first parameter is the state. The parameter's name chooses
what it receives: `text` the state's text, `state` an `lq.State` (value and metadata), anything else
the value. `lq.first_command` registers a source command, which takes no state. A parameter named
`context` receives an `lq.Context` (`evaluate`, `info`, `warning`, `error`, `is_cancelled`), and
`*args` takes every remaining query parameter. Both decorators accept `name=`, `namespace=`,
`label=`, `doc=`, `filename=`, `volatile=` and `cached=`, plus `env=` to register in an environment
other than the default.

The bare decorators and `lq.evaluate` use one shared `lq.default_environment()`. For isolation
(tests, several configurations), make your own and use its bound decorators:

```python
import polars as pl

env = lq.Environment()                      # or Environment(config=…, conversion="strict", pickle=True)

@env.first_command
def make_frame() -> pl.DataFrame:
    return pl.DataFrame({"a": [1, 2, 3]})

df = env.evaluate("make_frame/ns-pl/head-2")  # a Python command feeding a Rust one
env.shutdown()
```

Every environment has `liquers-lib`'s built-in commands (`to_text`, `commands_doc`, `ns-pl`, images,
records, templates). Values cross structurally: `None`, `bool`, `int` (64-bit), `float`, `str`,
`bytes`, `list` and `dict` arrive as themselves, a `polars.DataFrame` and a PIL image cross as
Liquers values, and anything else is kept as an opaque `py.Object` (refused instead with
`conversion="strict"`). An opaque object is stored only with `pickle=True`, and a pickle-off
environment never unpickles stored bytes. Errors are raised as `lq.LiquersError`, through a
subclass per `ErrorType` (`lq.KeyNotFoundError`, `lq.ExecutionError`, …); a command may raise one
and its type is kept.

**Late registration.** A command registered after the environment has been used takes effect on the
next evaluation: the environment is rebuilt from everything declared on it, and the store is kept.
The asset cache is not, and the replaced environment is kept until `shutdown()`
(`LANGUAGE-INTEGRATIONS-REBUILD-ENVIRONMENT-ON-REGISTRATION`), so register commands up front where
you can.

**Waiting, interrupting and shutting down.** `evaluate` and `AssetRef.get` block with the GIL
released. Ctrl-C raises `KeyboardInterrupt` in a waiting call, and a wait still outstanding when
`shutdown()` is called raises `lq.CancelledError`; leaving a wait either way does not cancel the
asset (use `AssetRef.cancel()`). `shutdown()` is idempotent, and every later use of the
environment, registering commands included, raises `lq.GeneralError`.

## Layout

This is a mixed Rust/Python project. The Rust crate (`src/`) builds the native extension
`_liquers._liquers`, inside the private package `python/_liquers/`, whose `__init__.py` re-exports
it. The public package is `python/liquers/`: one submodule per Rust module (`query.py`,
`commands.py`, … `lui.py`), each importing its names from `liquers/_backend.py`, the only module
that imports `_liquers`; `__init__.py` re-exports every name of every submodule. A class registered
in `src/lib.rs` needs `module = "liquers.<sub>"` on its `#[pyclass]`, an import in `_backend.py`,
an entry in that submodule's `__all__`, and a declaration in `liquers/<sub>.pyi` (re-exported by
`liquers/__init__.pyi` and `_liquers/__init__.pyi`): the type declarations are written by hand, and
`tests/test_STUBS_declarations.py` fails on a name, method or parameter that the runtime has and
the declarations do not, or the other way round. `tests/test_LAYOUT_submodules.py` checks that
each name has exactly one home. `py.typed` marks both packages as typed.

## Supported Python

**CPython 3.10 to 3.15; PyPy 3.11 or newer.** PyO3 0.30 also builds for CPython 3.9, but 3.9
reached its end of life in October 2025, so the floor is 3.10 (decided 2026-10-31).
`pyproject.toml` declares `requires-python = ">=3.10,<3.16"` to match CPython. That field cannot
state a narrower range per implementation, so PyPy 3.10 is inside it but fails the build.

No environment override is needed when a supported interpreter is directly discoverable,
including the cloud dev environment's CPython 3.13. On Windows, the Microsoft Store execution
alias can shadow an installed interpreter. If `python` says it is not installed but `py -3` works,
restart the terminal or editor after installation; for the current PowerShell session, select the
real executable explicitly before running Cargo:

```powershell
$env:PYO3_PYTHON = py -3 -c "import sys; print(sys.executable)"
```

**Free-threaded CPython (3.14t)** is supported: the extension declares that it does not need the
GIL, so importing `liquers` leaves it off, and the whole suite passes on 3.14t as well as on 3.13
(`specs/design/liquers-py-async/`). `PYTHON=$(uv python find 3.14t) bash scripts/test-liquers-py.sh`
runs it. CI runs the suite on CPython 3.10, 3.14 and 3.14t (`.github/workflows/liquers-py-tests.yml`);
3.14t runs without polars, which has no free-threaded wheel, so its polars tests skip. PyPy is not
tested in CI.

## Building and testing

```bash
bash scripts/test-liquers-py.sh
```

run from the repository root, does the whole loop: it creates (or reuses) a virtual environment at
`target/liquers-py-venv-<interpreter>` (one per interpreter, so `PYTHON=python3.13 bash
scripts/test-liquers-py.sh` really tests 3.13), installs `maturin`, `pytest`, `polars`, `pillow`,
`pyarrow`, `pandas` and `pdoc` into it (wheels only; a test needing a missing package skips), and on
CPython 3.14 with the GIL the pinned `mypy` and `pyright` for the `STUBS` checks, runs `maturin develop --features debug-handles` to build and install the `liquers` package,
runs `pytest liquers-py/tests`, then the package docstring's `>>>` example
(`pytest --doctest-modules`, `specs/guides/API_DOCUMENTATION_GUIDE.md` §8), builds the API reference with `scripts/build-liquers-py-docs.sh`
(`pdoc`, into `target/liquers-py-docs/`; published at
<https://orest-d.github.io/liquers/api/python/liquers.html>), and then runs the crate's Rust
unit tests. Extra arguments are passed to pytest (`bash scripts/test-liquers-py.sh -k parse`).
`cargo clean` removes the environment along with the rest of `target/`; the next run recreates it.

The pieces on their own:

```bash
cargo check -p liquers-py --lib --tests              # compile only
cargo test -p liquers-py --no-default-features --lib # Rust unit tests
```

`--no-default-features` matters for the second: the default `extension-module` feature leaves the
Python symbols for the loading interpreter to supply, so a test binary built with it fails to link
(`Cargo.toml` explains).

Python test modules are named for the feature they test, `test_<FEATURE>_<topic>.py`
(`specs/guides/LANGUAGE-INTEGRATION_GUIDE.md` §3). The one exception is `test_GUIDE_examples.py`,
which runs every example in `specs/guides/PYTHON_GUIDE.md` and every complete example (a block that
imports `liquers`) of the user guide in `docs/guides/python/`.

## Releasing

`.github/workflows/liquers-py-release.yml` builds the sdist and the wheels of a **release scope**,
tests every wheel in a fresh venv on its own runner, and checks what it links:

| Scope | Wheels |
|---|---|
| `full` (the default) | fifteen: Linux x86_64 and aarch64, macOS arm64, Windows x86_64 and arm64, each `cp314-abi3`, `cp314t` and `cp315t` |
| `windows` | two: Windows x86_64 and arm64, `cp314-abi3` (every GIL-enabled CPython from 3.14) |

Both scopes publish the sdist too, so other platforms and interpreters can still build from source.
`scripts/check-wheel.py` defines the scopes: the `lock` job asks it for the matrix
(`--matrix <scope>`), and the `dist` job checks that the release holds exactly that scope's wheels.
A manual run takes the scope from its `scope` input; a tag push from the repository variable
`LIQUERS_PY_RELEASE_SCOPE`; with neither it is `full`.

**Once, before the first release** (on PyPI, TestPyPI and GitHub, by an owner):

1. On [PyPI](https://pypi.org/manage/account/publishing/) and on
   [TestPyPI](https://test.pypi.org/manage/account/publishing/), add a *pending* trusted publisher
   (the project does not exist yet): project `liquers-py`, owner `orest-d`, repository `liquers`,
   workflow `liquers-py-release.yml`, environment `pypi` on PyPI and `testpypi` on TestPyPI.
2. In the repository's Settings → Environments, create `testpypi` and `pypi`, and give `pypi` a
   required reviewer (yourself). No secrets are needed: trusted publishing uses the job's OIDC token.
3. Optionally, a dry run: Actions → liquers-py-release → Run workflow on `main` with the scope you
   want and `publish` unchecked. It builds and tests everything and publishes nothing.

**Each release:**

1. Raise `version` in the workspace `Cargo.toml` (`[workspace.package]`) if needed; every crate
   inherits it. The first release is the current `0.1.0`.
2. Choose the scope: set the repository variable `LIQUERS_PY_RELEASE_SCOPE` (Settings → Secrets
   and variables → Actions → Variables) to `windows` or `full`, or delete it for `full`.
3. Push the tag `liquers-py-v<version>` (`git tag liquers-py-v0.1.0 && git push origin
   liquers-py-v0.1.0`). The `lock` job refuses a tag that differs from the workspace version, and
   writes the scope into the run's summary. Instead of the variable, you can push the tag, cancel
   the run it starts, and run the workflow manually on the tag with a `scope` and `publish` checked.
4. The workflow publishes to the GitHub release and to TestPyPI, and checks that TestPyPI holds the
   files it built. Check `pip install --index-url https://test.pypi.org/simple/
   --extra-index-url https://pypi.org/simple/ liquers-py==<version>` on a target machine if you like.
5. The `pypi` job waits for a reviewer of the protected `pypi` environment. Approving it publishes
   to PyPI, which cannot be undone: a file name can never be uploaded again, even after deletion.
   The `pypi-usage` job then reports the project's storage on PyPI.
6. Verify: `https://pypi.org/project/liquers-py/<version>/#files` lists the files, and
   `pip install liquers-py==<version>` followed by `python -c "import liquers; print(liquers.__version__)"`
   works on each platform of the scope.

**A narrow release cannot be widened later.** PyPI refuses new files for a release older than 14
days (since July 2026), and a scope run's `dist` check wants exactly its own wheels, so the full set
for a version that shipped Windows-only comes as the next version, not as an upload to the old one.

**Storage and removing old releases.** PyPI keeps every file: a project may hold 10 GB in all and
100 MB per file, and yanking a release frees nothing. A `full` release is about 600 MB (fifteen
wheels of about 40 MB), a `windows` one about 80 MB, so the limit holds about sixteen full releases.
`scripts/pypi-usage.py` reads PyPI's public JSON API, prints every release with its size and the
total against the limit, and above 80% names the oldest releases to delete (never the newest five;
`--keep`, `--target` and `--limit-gb` change that); the `pypi-usage` job runs it after each release
and warns above 80%. Deleting is done by an owner in the web interface (PyPI → Your projects →
liquers-py → Releases → the release's Options → Delete): there is no API that an upload token or
trusted publishing may call, so no workflow can delete. Deleting breaks every install pinned to that
version, and its file names can never be reused; prefer yanking (same Options menu) when the aim is
only to stop new installs, and delete for space. Third-party tools such as `pypi-cleanup` delete by
logging in to the web interface with your password and TOTP, which is why the workflow does not use
them. A larger limit can be requested from PyPI (github.com/pypi/support, "Limit Request").
`specs/reference/PYTHON_INTEGRATION.md` §12 describes the pipeline.

## Conformance

Against the Python baseline profile of `specs/guides/LANGUAGE-INTEGRATION_GUIDE.md`; states as
defined in `specs/reference/CONFORMANCE_TERMS.md`. The design is `specs/design/liquers-py/`. Each
test is named for its ID, in `tests/test_<FEATURE>_*.py`.

| Feature | Selected level | Status | Limitations | Test evidence |
|---|---|---|---|---|
| `OBJECT` | Essential | COMPLETE | — | `test_OBJECT01`–`09` |
| `ERROR` | Essential | COMPLETE | A Python exception's class and message ride in `message`, its stack in `traceback` (`LANGUAGE-EXCEPTION-FIELDS-LOST-IN-TRANSPORT`) | `test_ERROR01`–`06`, `test_ERROR_wrapper_deserialization_raises_serialization_error`, `test_ERROR_stored_error_keeps_its_type`, `test_ERROR_wrapper_constructors_raise_typed_errors`, `test_ERROR_typed_wrapper_errors_are_still_exceptions` |
| `RUNTIME` | Essential | COMPLETE | `RUNTIME02` is `NA` until a Pyodide target exists | `test_RUNTIME01`, `03`–`06` |
| `VALUE` | Essential | COMPLETE | `VALUE12` is `NA` until a `Value` wrapper with operators exists | `test_VALUE01`–`13` |
| `ENVIRON` | Essential | COMPLETE | `config["recipes"]` lists the chain's providers, built-in and Python (`RECIPE`) | `test_ENVIRON01`–`08`, `test_ENVIRON_recipes_*` |
| `EVAL` | Essential | COMPLETE | `EVAL05`'s payload half is `NA` outside a UI: the payload (`SimpleUIPayload`) is set only by a UI model, where `UIUSE03` tests it, so only the context half is tested here | `test_EVAL01`–`06` |
| `COMMAND` | Essential | COMPLETE | No `realm=` on the decorators | `test_COMMAND01`–`14` |
| `ASYNCQ` | Optional | COMPLETE | `ASYNCQ07` is `NA`: Python has an async model. Cancelling an awaitable detaches by policy, so `ASYNCQ04` cancels with `cancel_async()`; `ASYNCQ05` shows detach by completion; `ASYNCQ08` raises on a liquers loop and warns elsewhere. The design is `specs/design/liquers-py-async/` | `test_ASYNCQ01`–`08`, `tests/test_ASYNC_loops.py` |
| `ASYNCCMD` | Optional | COMPLETE | All commands share one job queue (`CORE-ONE-JOB-QUEUE-FOR-ALL-COMMANDS`); `async_loops` sets the number of event loops | `test_ASYNCCMD01`–`06` |
| `STORE` | Optional | COMPLETE | Directions 1-3. `STORE18` is `NA`: Python cannot define `store_config` handlers yet (`LANGUAGE-STORE-CONFIG-FUNCTION-NOT-DEFINABLE`); a Python mount runs the Rust pipeline instead. `STORE12`'s override half is `NA`: a Python type cannot take a built-in name. `STORE06` on the OpenDAL `fs` type is an allowed failure (`STORE-OPENDAL-FS-CONCURRENT-WRITES-TO-ONE-KEY-FAIL`). The design is `specs/design/liquers-py-store/` | `test_STORE01`–`17` (`tests/test_STORE_conformance.py`, `test_STORE_configured.py`), `tests/test_STORE_python_protocol.py`, `tests/test_STORE_registration.py` |
| `RECIPE` | Optional | COMPLETE | A provider is registered as a factory (`register_recipe_provider_factory`) and placed by a `recipes:` entry; one type with different arguments makes several members. `env.recipes.recipe(key)` for a key no member has raises `GeneralError`, not `KeyNotFoundError` (`RECIPE-MISSING-RECIPE-IS-A-GENERAL-ERROR`). Python providers are invisible to `liquers-validate` (`VALIDATE-CANNOT-SEE-NON-STANDARD-RECIPE-PROVIDERS`). The design is `specs/design/liquers-py-recipes/` | `test_RECIPE01`–`07` (`tests/test_RECIPE_python_providers.py`), `tests/test_RECIPE_registration.py` |
| `RECORDS` | Optional | COMPLETE | `RECORDS09` is `NA`: Python has an async model (`async for`). `RECORDS11` is `NA`: Python does not implement the view or source traits (`liquers-py-records` Decision 4). Arrow, pandas and polars exits copy; the column buffers are lent, read-only. A command returning raw CSV bytes cannot be a manifest chunk (`BYTES-VALUE-HAS-NO-NAMED-DATA-FORMAT`). The design is `specs/design/liquers-py-records/` | `test_RECORDS01`–`10` (`tests/test_RECORDS_views.py`, `_columns.py`, `_arrow.py`, `_sources.py`), `tests/test_RECORDS_build.py` |
| `PACKAGE` | Optional | PARTIAL | The release half (`specs/design/liquers-py-package/`). `PACKAGE01` (an artifact for every claimed platform) is checked by the release workflow's `dist` job, which passed with all fifteen wheels and every wheel's tests on the five platforms on 2026-11-02 (PR #240); pull requests that do not touch the workflow build and test the Linux x86_64 abi3 wheel only. It stays `PARTIAL` because nothing is published until the first tag and Orest's approval (`PY-NO-PUBLISHED-WHEELS`) | `tests/package/test_PACKAGE_wheel.py`, run against an installed wheel: `PACKAGE02` `test_import_and_version`, `03` `test_quickstart_runs`, `04` `test_versions_agree`, `05` `test_documented_value_types`, `06` `test_extras`, `07` `test_wheel_contents` |
| `STUBS` | Optional | COMPLETE | Values are `Any` (a query result, `State.value`, a command's inputs), and so are pyarrow, pandas and polars objects: pyarrow and pandas ship no type information, and polars objects are `Any` for consistency. The checks run on CPython 3.14 with the GIL only, with mypy and pyright pinned. The design is `specs/design/liquers-py-stubs/` | `tests/test_STUBS_declarations.py` (stubtest, name and error-class comparisons, typed samples under `tests/typing/` with mypy `--strict` and pyright `strict`); `test_wheel_contents` |
| `DATANODE` | Optional | COMPLETE | Exact `dict` / `list` / `tuple` and scalars read automatically; other classes opt in on the type with `__liquers_data__`; a container subclass is opaque unless it opts in. A raise inside an opted-in protocol makes that node opaque, or in `keys()` gives no keys (no error channel in `DataNode`). There is no `keys_async` (`ASYNC-DATA-NODE-HAS-NO-KEYS`). The design is `specs/design/liquers-py-data-nodes/` | `DATANODE01`, `06`, `09` `tests/test_DATANODE_mapping.py` (`test_nested_mapping`, `test_cycles_navigate_and_refuse_json`, `test_view_is_live`); `02`–`05` same file (`test_adapter_agrees_with_conversion`, `test_scalar_edges`, `test_bytes_are_opaque`, `test_refused_structure_still_reads`); `07` `tests/test_DATANODE_protocols.py` (`test_only_opted_in_code_runs`); `08`, `10` `tests/test_DATANODE_render.py`; `11` `tests/test_DATANODE_views.py` (`test_frame_cell_without_conversion`, `test_async_nodes_*`) |
| `TEMPLATE` | Optional | COMPLETE | `render` / `expand` / `validate_template` on `Environment` and `Context` (sync and `_async`); `template_command` declares an alias of `template/render`, kept across rebuilds; `lq.link` declares default links. A call escapes only with `html=True`; a command escapes for an `.html` result. Validation is `validate_template` (`validate()` is the registry check). The design is `specs/design/liquers-py-templates/` | `TEMPLATE01` `tests/test_TEMPLATE_commands.py::test_builtin_commands`; `02` `test_template_command_needs_no_function`, `test_template_command_survives_rebuild`; `03` `test_editing_the_template_invalidates`; `04` `tests/test_TEMPLATE_top_level.py::test_expand_over_a_dict`; `05` `test_calls_match_the_commands`, `test_two_frames_at_top_level`; `06` `tests/test_TEMPLATE_commands.py::test_in_command_render_records_dependencies`; `07` `test_strict_raises_with_position`, `test_recovering_modes_warn`; `08` `test_escaping_is_explicit`; `09` `tests/test_TEMPLATE_validate.py`; `10` `tests/test_TEMPLATE_commands.py::test_nested_python_renders`; `11` `test_link_default_cwd` |
| `PIPELINE` | Optional | COMPLETE | A pipeline is a Python list or dict in the JSON form, or an `lq.Pipeline`; `evaluate` (sync and `_async`, on `Environment` and `Context`) takes one, `get_asset` does not. Editors are wrapped (`pipeline_editor`, `query_editor`, `lq.ActionEditor`); `pipeline_command` is a declaration kept across rebuilds. Inside a command a relative key is refused by liquers-py (`CONTEXT-APPLY-AD-HOC-SKIPS-RELATIVE-PIPELINE-KEYS`). The design is `specs/design/liquers-py-pipelines/` | `PIPELINE01` `tests/test_PIPELINE_evaluate.py::test_pipeline_evaluates_as_its_query`; `02` `test_structured_argument_arrives_whole`; `03` `tests/test_PIPELINE_convert.py::test_not_representable_names_the_rule`; `04` `tests/test_PIPELINE_commands.py::test_pipeline_command_runs_as_the_long_query`; `05` `tests/test_PIPELINE_editors.py::test_refused_edit_changes_nothing` |
| `WEBSERV` | Optional | PARTIAL | `WEBSERV01`–`05` pass: `env.serve()` starts liquers-axum's standard server from the configuration's `server` section, in the background (an owned `lq.Server`) or the foreground, with a graceful two-stage shutdown. `WEBSERV06`–`08` are `NS`: Python request handlers and middleware are not offered (`PY-WEB-SERVER-CANNOT-TAKE-PYTHON-HANDLERS`). No authentication, writes on by default (`SECURITY-SENSITIVE-SETTINGS-ARE-NOT-DOCUMENTED`). The design is `specs/design/liquers-py-web-server/` | `test_WEBSERV01`–`05` and the other tests of `tests/test_WEBSERV_server.py`; `tests/test_CONFIG_document.py` for the configuration document |
| `UIUSE` | Optional | COMPLETE | `env.ui()` holds a model driven in the background; `ui.run()` opens the egui window (every wheel carries egui, feature `gui`). Deviations from Appendix A: `UIUSE01` is a foreground `ui.run()` on the main thread, not a background start; `UIUSE03` reads `context.element`, not `context.query`; `UIUSE04` observes statuses (`Processing`…`Ready`), not progress fractions; `UIUSE06` gives an element query B while A runs, not generations; `UIUSE08` allows `close()` from any thread and refuses `run()` off the main thread. Elements cannot be written in Python (`UIDEF`); a slow submitted action holds up the model (`WEB-UI-FREEZES-WHILE-A-QUERY-AWAITS`). The designs are `specs/design/liquers-py-ui/` and `specs/design/liquers-py-ui-window/` | `UIUSE01` `tests/test_UIUSE_window.py::test_UIUSE_WINDOW01_*` and `tests/test_UIUSE_model.py::test_UIUSE_show_a_query_without_a_window`; `02`–`07` `tests/test_UIUSE_model.py::test_UIUSE02_*`…`test_UIUSE07_*`; `08` `test_UIUSE_WINDOW02_*`; the window tests (`gui`) run under a display, in CI under `xvfb-run` |
| `ACCESSOR` | Optional | PARTIAL | Direction 1 (use) is complete: `env.accessor(query)` and `env.memory_accessor(value)` give an `lq.Accessor` over the Rust accessor, which crosses commands both ways as the same handle; each wrapper keeps its own token, a conflict is `StatusConflictError` with the current `token`, and callbacks run only on a thread that asks (`process_events`, `wait_event`, `events()`). Direction 2 (define a root or a step in Python) is `NA` (`ACCESSOR-CANNOT-BE-IMPLEMENTED-IN-PYTHON-OR-JAVASCRIPT`). The design is `specs/design/settable-value-accessor/` | `test_ACCESSOR01`–`07` (`tests/test_ACCESSOR_use.py`) |
| `DOCS` | Optional | PASS | `DOCS04`: every public name has a docstring and a signature, and `scripts/build-liquers-py-docs.sh` renders them with pdoc (published on the documentation site) | `DOCS03` is `test_GUIDE_examples.py`; `DOCS04` is `test_DOCS04_*` (`tests/test_DOCS_docstrings.py`, `tests/test_DOCS_api_reference.py`) and the script, which `test-liquers-py.sh` runs; `DOCS01`, `02`, `05`–`07` reviewed |

`ASYNCQ`, `ASYNCCMD`, `STORE`, `RECIPE`, `RECORDS`, `PACKAGE`, `STUBS`, `DATANODE`, `TEMPLATE`, `PIPELINE`, `WEBSERV`, `UIUSE`, `ACCESSOR` and `DOCS` are outside the baseline profile. Every Essential feature is `COMPLETE` and every required check passes; each `NA` item carries
its reversing condition. The Python baseline profile is therefore `CONFORMANT`.
