# Liquers Development Guide

## Project Structure

```
liquers-core/     # Core abstractions (Query, Key, Store, Assets, Commands)
liquers-macro/    # register_command! function-like proc-macro
liquers-store/    # Storage backends (OpenDAL integration, config)
liquers-records/  # Record streams: columnar tables, views, sources, manifests, table formats
liquers-template/ # Query-aware Mustache templates (parser, renderer, query templates)
liquers-markdown/ # Lossless, query-aware Markdown block parser (sections, addresses, links)
liquers-lib/      # Command library, Rich value types (Polars DataFrames, egui UI, images)
liquers-mcp/      # Commands served as MCP tools (rmcp; depends on liquers-core only)
liquers-agent/    # Agent memory binary: ns-mem tools over MCP stdio and the CLI
liquers-axum/     # HTTP REST API server
liquers-web/      # Browser/JavaScript bindings (wasm32-only)
liquers-py/       # Python bindings (PyO3)
liquers-docs/     # Builds the user guides: expands chapter templates, writes mdBook/Pandoc sources
docs/             # User documentation: the site's home page and the user guides (docs/guides/)
specs/            # Internal documentation — see specs/README.md
  reference/      #   how the system is; must be true at HEAD
  guides/         #   how to work on it
  design/<slug>/  #   why each change was made
  issues/         #   what is wrong or missing
  archive/        #   what was true on a date; never edited
```

**Dependency flow**: `liquers-core` ← `liquers-macro` ← `liquers-store` ← `liquers-lib` ← `liquers-axum` / `liquers-web`;
`liquers-core` ← `liquers-records` ← `liquers-lib` (feature `records`). `liquers-records` depends on
`liquers-core` only, so a crate built on records need not pull in `liquers-lib`. Likewise
`liquers-core` ← `liquers-template` ← `liquers-lib` (feature `templates`),
`liquers-core` ← `liquers-markdown` ← `liquers-lib` (with `records`; feature `markdown` adds `ns-md`), and
`liquers-core` ← `liquers-mcp` ← `liquers-agent` (which also uses `liquers-lib` with `mem` and `markdown`).

**Key specs**: See `specs/reference/VISION.md` for the project's purpose, vision and strategy (background for design and review work), `specs/reference/PROJECT_OVERVIEW.md` for architecture, `specs/reference/REGISTER_COMMAND_FSD.md` for macro details, `specs/reference/ASSETS.md` for asset lifecycle.

## Documentation

Map: `specs/README.md` · Rules: `specs/DOCS_STRUCTURE_GUIDE.md` · Index: `specs/index.csv`

**If you find a defect, gap or limitation you are not fixing, file it before you finish the task.**
This applies to anything you notice in passing — a wrong result, a TODO you had to work around, an
API that cannot express what you needed. Mentioning it only in your reply does not record it, and
it is lost the moment the session ends.

Create `specs/issues/<ID>.md`, where `<ID>` is `SCREAMING-KEBAB` naming the problem rather than the
fix, with `status: draft` and `priority` / `complexity` / `area` filled — guess rather than leave
blank, since review corrects a wrong guess and nothing corrects an empty field. Search
`specs/index.csv` first so you do not file a duplicate.

**Do not open a GitHub issue.** That happens when work starts, not when a problem is recorded.
Only file one when the owner explicitly asks for it.

Template, field vocabularies and the full procedure: `specs/DOCS_STRUCTURE_GUIDE.md` §4.8. Filing
needs no network, no account and no permission — record what you found and carry on.

**API docs.** A module's documentation — rustdoc `//!`, a Python module docstring, the JavaScript
`@packageDocumentation` — follows `specs/guides/API_DOCUMENTATION_GUIDE.md`: purpose, main
components, where it is used, related concepts, an executed example. Bring the module doc of any
module you touch up to it, and run `python3 scripts/check_api_docs.py <file>` before pushing; a
design names the modules whose docs change in Phase 1 (`- API docs:`).

**User guides.** `docs/guides/{rust,python,web}/` holds three book-like guides for people *using*
Liquers, with the same chapters in each. They are hand-edited, written *from* `specs/` (each
chapter's `sources:`) and published to GitHub Pages by `.github/workflows/docs-site.yml`; nothing
under `docs/` links into `specs/`. Read `specs/guides/USER_DOCS_EDITING_GUIDE.md` before editing a
chapter. Edit one only when asked or within a design; a design's Phase 5 reviews the chapters
`python3 scripts/docs_index.py chapters-for <affects_docs>` lists.

**New features: language integration and user docs.** When a completely new feature is
implemented (not a fix or internal refactor), clarify up front whether the language integrations
are impacted. Decide whether `specs/guides/LANGUAGE-INTEGRATION_GUIDE.md` needs a new or extended
feature ID, and for each existing integration — Python (`liquers-py`) and JavaScript
(`liquers-web`) — whether updating it is **in scope**, comes **later** (file an issue naming the
guide's feature ID) or is **not needed** (say why). Also decide which user documentation changes:
the chapters of `docs/guides/{rust,python,web}/`, and the specs reference and guide documents. A
design records this in Phase 1 (`## Language Integration`, `User guides:` line;
`liquers-project` skill); outside a design, ask the user when the answer is unclear.

Also:
- Never edit a file under `specs/archive/`. An issue or feature document owns its `status:` even
  when it has a `github:` number; the person or agent concluding work updates it under
  `DOCS_STRUCTURE_GUIDE.md` §4.3.
- A PR that adds a design folder, or moves one to `complete`, updates `specs/README.md`.
- A change to a `reference/` or `guides/` document adds a `## History` row and bumps `reviewed:`
  in the same commit (§9.2).

## Architecture Rules

### Where Code Goes
- Query language, parsing, plans: `liquers-core/src/query.rs`, `liquers-core/src/parse.rs`, `liquers-core/src/plan.rs`
- Storage traits and implementations: `liquers-core/src/store.rs`, `liquers-store/src/`
- Command execution framework: `liquers-core/src/commands.rs`, `liquers-core/src/command_metadata.rs`
- Asset lifecycle: `liquers-core/src/assets.rs`
- New value types (DataFrames, images): `liquers-lib/src/value/`
- New storage backends: `liquers-store/src/`
- New commands: `liquers-lib/src/commands.rs`
- Polars DataFrame operations: `liquers-lib/src/polars/` (see `specs/reference/POLARS_COMMAND_LIBRARY.md`)
- Record streams — the data model, views, table formats, manifests, sources and the manifest recipe
  provider: `liquers-records/src/`. The glue that needs `liquers-lib`'s `Value` — `ExtValue::RecordView`
  / `RecordSource`, `to_record` / `to_record_source`, the `ns-rec` commands, the polars bridge:
  `liquers-lib/src/records/` (design: `specs/design/record-streams/`)
- Python bindings: `liquers-py/src/` (environment handle, command adapter, value bridge, error
  mapping) and the `liquers` package in `liquers-py/python/liquers/` (decorators, error classes).
  A Python object is `py.Object` in `ExtValue::Foreign`; Python commands are closures, not
  `pycall` aliases. Contract: `specs/reference/PYTHON_INTEGRATION.md`; usage:
  `specs/guides/PYTHON_GUIDE.md`; conformance matrix: `liquers-py/README.md`; guidance:
  `specs/guides/LANGUAGE-INTEGRATION_GUIDE.md` §6 Python
- Agent memory: the `ns-mem` commands in `liquers-lib/src/mem/` (feature `mem`); serving commands
  as MCP tools in `liquers-mcp/`; the binary, its built-in tool set and query guide in
  `liquers-agent/` (`specs/reference/AGENT_MEMORY_SERVICE.md`). This repository's specs as a
  memory: `memory/liquers-specs.yaml`
- Markdown parsing (blocks, sections, addresses, links): `liquers-markdown/src/`; the `ns-md`
  commands: `liquers-lib/src/markdown/` (reference: `specs/reference/MARKDOWN.md`)
- Template language (parser, renderer, query templates, hosts): `liquers-template/src/`; the
  `ns-template` commands, `ContextHost` and the store folder node: `liquers-lib/src/template/`
  (reference: `specs/reference/TEMPLATE_LANGUAGE.md`)

### Key Types
- `Query`, `Key`, `ActionRequest` - query DSL (`liquers-core/src/query.rs`)
- `Value` (layer 1) → `State<V>` (layer 2) → `Asset` (layer 3) - value encapsulation
- `Environment` - global services (store, assets, commands)
- `Context` - per-command execution context
- `Error` with `ErrorType` - all errors use `liquers_core::error::Error`

## Code Conventions

### Match Statements

Match statements of enums should be explicit; avoid the default match arm (`_ =>`).
This ensures future changes (new `Status` variants, `Step` types, channel messages) trigger compile errors.

### Error Handling
```rust
use liquers_core::error::{Error, ErrorType};

// DO: Use typed error constructors
Error::key_not_found(&key)
Error::general_error("message".to_string())
Error::from_error(ErrorType::General, external_error)

// DON'T: Use Error::new directly
// Error::new(ErrorType::ParseError, "...")  // Avoid this
```

### Diagnostic Output

Library code must never write to **stdout**. Use `eprintln!`, never `println!`:

```rust
// DO: diagnostics go to stderr
eprintln!("Recipe already has CWD set to {:?}", recipe.cwd);

// DON'T: this corrupts machine-readable stdout
// println!("Recipe already has CWD set to {:?}", recipe.cwd);
```

Stdout is reserved for a binary's *intended* output — CLI tools serialize JSON/YAML there, and a
stray `println!` anywhere in the libraries they link makes that output unparseable. The rule is
blanket (it applies inside `#[cfg(test)]` modules too) so nobody has to reason about whether a
given line sits in a code path some future binary will call. Only `[[bin]]` targets, examples and
doc-comment examples print to stdout.

### Async Patterns
- Default to async (`AsyncStore`, `AsyncStoreRouter`)
- Use `#[async_trait]` for async trait methods
- Tokio runtime with `sync`, `rt`, `macros`, `time` features
- There is no synchronous store trait (removed by `CORE-SYNC-STORE-TRAIT-OBSOLETE`); implement `AsyncStore`

### Naming
- Traits: `ValueInterface`, `ExtValueInterface`, `AsyncStore`, `CommandExecutor`
- Async variants: prefix with `Async` (e.g., `AsyncStoreRouter`)
- Builders: `StoreRouterBuilder`, `PlanBuilder`
- Test modules: `#[cfg(test)] mod tests { ... }` at end of file

### Serialization
- Use `serde` with `Serialize, Deserialize` derives
- First-class support for JSON, YAML, and TOML
- Environment variables: `${VAR_NAME}` syntax in configs

## Testing

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_functionality() { ... }

    #[tokio::test]
    async fn test_async_functionality() { ... }
}
```

- Unit tests in same file, integration tests in `tests/`
- Use `parse_key()`, `parse_query()` helpers for test setup
- Memory stores for testing: `AsyncMemoryStore::new(&Key::new())` — no wrapper; `AsyncStoreWrapper` no longer exists
- See `liquers-core/tests/async_hellow_world.rs` for full flow: Environment with memory store, RecipeProvider, command registration, query evaluation

## Building and testing

**Minimum Rust: 1.95** (`[workspace.package] rust-version` in `Cargo.toml`, set by the egui 0.36 / sysinfo 0.39 dependencies; a minimum, not a pin — on an older toolchain run `rustup update stable`).

**`liquers-py` supports CPython 3.10–3.15 and PyPy 3.11 or newer** (PyO3 0.30); no build override
is needed — see `liquers-py/README.md`. Release wheels cover CPython 3.14+ only (`cp314-abi3`,
`cp314t`, `cp315t` on five platforms, or with the `windows` release scope only the two Windows
`cp314-abi3` wheels; `.github/workflows/liquers-py-release.yml`); every other
interpreter builds from the sdist (none is on PyPI yet: `PY-NO-PUBLISHED-WHEELS`). Its tests run with `bash scripts/test-liquers-py.sh`
(venv under `target/`, `maturin develop`, pytest, then its Rust unit tests).

Rust debug builds of this workspace are large — large enough that a full build does not fit in a
cloud dev environment (Claude Code on the web caps sessions at **30 GB of disk**, and `df` reports
the allowance, not the machine). The settings below are already applied; this section records what
they are worth so nobody removes them by accident.

### Default test command

```bash
cargo test -p liquers-lib --lib --tests     # the normal loop: unit + integration, no examples
cargo test -p liquers-records --all-features --lib --tests   # records work: builds core only
cargo test -p liquers-mcp                   # MCP engine: builds core only
cargo test -p liquers-markdown              # Markdown parser: builds core only
cargo test -p liquers-agent                 # agent memory end to end (needs Rust 1.96: s3s)
cargo test -p liquers-docs                  # user-guide builder; also checks the real docs/guides
```

The documentation site builds with `bash scripts/build-docs.sh --skip-api` (needs `mdbook`,
`pandoc` and `typst`; a missing tool skips its step) into `target/docs-site/`;
`cargo run -p liquers-docs -- check` checks the guides with none of them. CI and Pages:
`specs/guides/GITHUB_ACTIONS_GUIDE.md`.

`liquers-lib` is where most work lands and it transitively builds `liquers-core`, `liquers-macro`
and `liquers-store`. Run the browser tests **separately, after `cargo clean`** — they build a
different target and their own crate:

```bash
cargo clean
cd liquers-lib/examples-web/ui_spec_demo && trunk build && npx playwright test
```

Avoid `cargo test --workspace` in a constrained environment: it also builds the examples and every
crate's test binaries at once, which is what exhausts the allowance.

### Feature matrix

The default loop builds one feature configuration. `egui`, `image-support`, `polars`, `webui`,
`records`, `records-ipc`, `records-parquet`, `templates`, `mem` and `markdown` are all optional (all but `webui` on by default), and a missing `#[cfg]` compiles fine with the defaults on while breaking a
minimal or wasm build. `scripts/check-build-matrix.sh` checks every configuration, library **and
test targets**, plus the wasm32 target, `liquers-store`'s feature split and `liquers-records`' own
`ipc` / `parquet` features:

```bash
bash scripts/check-build-matrix.sh          # see the script's final computed total
```

Run it after touching a `#[cfg(feature = …)]`, an optional dependency, or a `match` over
`ExtValue`. The wasm32 rows need `rustup target add wasm32-unknown-unknown`.

To *run* the tests of one configuration rather than only check it:

```bash
cargo test -p liquers-lib --no-default-features --lib --tests
cargo test -p liquers-lib --no-default-features --features polars --lib --tests
cargo test -p liquers-lib --no-default-features --features egui --lib --tests
cargo test -p liquers-lib --no-default-features --features image-support --lib --tests
cargo test -p liquers-lib --no-default-features --features webui --lib --tests
cargo test -p liquers-lib --no-default-features --features records --lib --tests
cargo test -p liquers-lib --no-default-features --features templates --lib --tests
cargo test -p liquers-lib --no-default-features --features mem --lib --tests
cargo test -p liquers-lib --no-default-features --features markdown --lib --tests
cargo test -p liquers-records --lib --tests                 # no formats beyond the built-in ones
```

Each test file that needs an optional dependency is gated — `#![cfg(feature = "…")]` at file level
when the whole file needs it, `#[cfg(feature = "…")]` on the single test when it does not — so a
reduced configuration runs the subset that applies instead of failing to compile. Tests comparing
against `specs/command_registry.yaml`, which is exported with the default features, are gated on
all seven groups (`egui`, `image-support`, `polars`, `records`, `templates`, `mem`, `markdown`).

### liquers-web

`liquers-web` is **wasm32-only** and is excluded from `default-members`, so the commands above
never build it. It has three test loops, because three different things are being tested — run
them after `cargo clean`, separately from the native loop:

```bash
# Conformance suites, under Node. No browser needed; this is the routine loop. `records` is
# opt-in (off by default), so run it both ways.
cargo test -p liquers-web --target wasm32-unknown-unknown --features debug-handles
cargo test -p liquers-web --target wasm32-unknown-unknown --features debug-handles,records

# Suites that need a real browser API (`localStorage`). Requires a chromedriver whose major
# version matches the installed browser.
CHROMEDRIVER=$(which chromedriver) cargo test -p liquers-web \
  --target wasm32-unknown-unknown --features browser-tests

# Declarations and artifact structure.
./liquers-web/scripts/check-stubs.sh --build             # default build: record classes absent
./liquers-web/scripts/check-stubs.sh --build --records   # with records

# The delivery form, in a real browser.
cd liquers-web/tests/e2e && npm install && npx playwright test

# The examples of specs/guides/JAVASCRIPT_GUIDE.md, under Node. Needs a wasm-bindgen CLI of the
# crate's version (`cargo install wasm-bindgen-cli --version <Cargo.lock's>`).
./liquers-web/scripts/test-guide-examples.sh
```

`--features debug-handles` is test-only: it exposes a live count of retained JavaScript function
handles so `RUNTIME05` can assert handle release deterministically instead of depending on GC
timing. `--features browser-tests` is also test-only: it compiles the files carrying
`wasm_bindgen_test_configure!(run_in_browser)`, which are gated off by default because one such
file makes the *whole* Node loop demand a WebDriver. See `liquers-web/README.md`, which also
records what to do when the chromedriver and browser versions cannot be matched.

### Applied measures, in order of effect

Measured on a cold `cargo test -p liquers-lib --lib --tests` (`cargo clean` before each,
`CARGO_INCREMENTAL=0`, all 14 suites passing in every configuration):

| Configuration | `target/` | Wall time |
|---|---|---|
| Full debug info + vendored OpenSSL (former default) | 22.5 GB | 6m17s |
| …system OpenSSL | 22.1 GB | 4m48s |
| **…+ thin debug info (current settings)** | **4.2 GB** | **3m03s** |
| …but `[profile.test]` inheriting line tables | 9.4 GB | 3m30s |
| …`--release` instead | 2.5 GB | 12m05s |

1. **Thin debug info** — `[profile.dev] debug = "line-tables-only"` and `[profile.test] debug = 0`
   in the workspace `Cargo.toml`. **81% smaller and 36% faster**, and it costs less than it sounds:
   a failing assertion still reports its own `file:line`, because that comes from `#[track_caller]`
   rather than debug info. What is lost is line numbers in `RUST_BACKTRACE` frames and full
   debugger support — recover either temporarily with `RUSTFLAGS="-Cdebuginfo=2" cargo test …`.
2. **No vendored OpenSSL** — `liquers-lib` no longer depends on `openssl` at all (first it stopped
   vendoring it, which took ~90 s off every cold build, then the dependency was removed). TLS comes
   from `rustls` with `aws-lc-rs` and `ring`, which need only a C compiler. The one exception is
   `liquers-axum`'s test targets: its dev-dependency `reqwest` uses the default `native-tls`, so
   `cargo test -p liquers-axum` needs OpenSSL development headers (`libssl-dev`); no other build
   does (`cargo tree -i openssl-sys -e normal` is empty for every crate).
3. **`CARGO_INCREMENTAL=0`** for one-shot/CI-style runs. Incremental caches reached ~2 GB here and
   buy nothing when the build is not repeated.

### Not recommended

- **`--release` for the routine test loop.** Smallest on disk, but 4× slower to build, and it
  changes what the tests exercise: `debug_assertions` and integer-overflow checks are off, so
  `debug_assert!` never runs. Use it deliberately (a performance check), not as the default.
- **Raising the ceiling.** There is no setting for it; cloud sessions are fixed at ~16 GB RAM and
  30 GB disk. For genuinely bigger workloads the documented route is Remote Control (Claude Code
  against your own hardware).

The table's figures are **clean-build** sizes. Changing a profile setting does not invalidate
artifacts built under the previous one, so a `target/` that has seen several configurations grows
well past them — run `cargo clean` after editing a profile if the size matters.

### When a build fails with "No space left on device"

Deletes still succeed while writes fail, so recovery is local: `cargo clean` (or delete
`target/debug/incremental` and `target/debug/examples` first, which is usually enough). Check with
`df -h /` — "Avail" near zero with a low "Used" means the allowance is spent, not that the machine
is broken.

### Building on Windows (ring needs clang on ARM64)

The default builds of `liquers-lib` (feature `polars`, via Parquet → `object_store` → `ring`) and
`liquers-store` (its OpenDAL cloud services, via `reqsign` → `ring` and `rustls` → `aws-lc-sys`),
and everything built on them, compile the `ring` C/assembly code. `cargo doc` does too: rustdoc
runs every dependency's build script. On **x86_64 Windows** the Visual Studio Build Tools
("Desktop development with C++") are enough. On **ARM64 Windows** (`aarch64-pc-windows-msvc`)
ring insists on `clang`, and without it the build stops with
`failed to find tool "clang": program not found`. Install LLVM once:

```powershell
winget install --id LLVM.LLVM     # native ARM64 build; adds C:\Program Files\LLVM\bin to PATH
winget install --id Kitware.CMake # aws-lc-sys uses it on some targets
```

Quit and reopen any editor that was already running, then open a new shell and check
`where.exe clang` and `clang --version`: an integrated terminal inherits the editor process's old
`PATH`, so opening a new terminal tab alone does not see a newly installed LLVM. (Alternatively, add
the *C++ Clang Compiler for Windows* component to the Build Tools in the Visual Studio Installer and
put `VC\Tools\Llvm\ARM64\bin` on `PATH`.) `cargo clean -p ring` afterwards if a failed build is
cached.

`cargo doc --workspace --no-deps` also builds `liquers-py`, whose PyO3 build script must run a
supported interpreter. On Windows, `where.exe python` may list the Microsoft Store execution alias
before the real installation; that alias reports "Python was not found" even when `py -3` works.
Restart the editor after installing Python. If the alias still wins, select the real interpreter in
the current PowerShell session explicitly:

```powershell
$env:PYO3_PYTHON = py -3 -c "import sys; print(sys.executable)"
& $env:PYO3_PYTHON -c "import sys; print(sys.executable)" # verify the selected interpreter
cargo doc --workspace --no-deps
```

`PYO3_PYTHON` only needs to be set for commands that build `liquers-py`; it may also be set to a
literal path returned by the first command. Do not point it at the `py.exe` launcher itself.

Without clang, these configurations are ring-free and document fine:

```bash
cargo doc --no-deps -p liquers-core -p liquers-records -p liquers-template -p liquers-markdown -p liquers-mcp
cargo doc --no-deps -p liquers-store --no-default-features --features async_store
cargo doc --no-deps -p liquers-lib --no-default-features --features egui,image-support,records,records-ipc,records-parquet,templates,mem,markdown
```

Fencing the native requirement behind features is `RING-NEEDS-CLANG-ON-WINDOWS-ARM64`.

## Constraints

### Do NOT
- Use `unwrap()` or `expect()` in library code (only in tests)
- Use `println!` in library code (use `eprintln!` — stdout belongs to the binary's output)
- Create new error types outside `liquers_core::error`
- Use `Error::new` directly
- Use blocking I/O in async contexts
- Add a synchronous store trait or implementation (async only; see `specs/reference/STORE_SEMANTICS.md`)
- Modify Query/Key encoding without updating `specs/reference/PROJECT_OVERVIEW.md`

### Performance-Sensitive Areas
- Query parsing (`liquers-core/src/parse.rs`) - used on every request
- Key encoding/decoding (`liquers-core/src/query.rs`) - frequent operations
- Asset lookups in `AssetManager` - use `scc` concurrent map

## Modifying Existing Code

### Before Changing APIs
1. Check if type is used in `liquers-py` (Python bindings break easily)
2. Check `register_command!` macro usage in `liquers-lib`
3. Update `specs/reference/PROJECT_OVERVIEW.md` if core concepts change

### Refactoring Guidelines
- Prefer extending traits over modifying them
- Add new methods with default implementations when possible
- Keep `liquers-core` minimal; rich features go in `liquers-lib`

## Common Tasks

### Adding a Command

The `register_command!` macro is a **function-like macro** (not an attribute macro) with a custom DSL.
The actual function must be defined SEPARATELY, then registered via the macro.

**Read `specs/guides/COMMAND_REGISTRATION_GUIDE.md` whenever you create, change or design a
command** — in code, in a design document's signatures, or in a review. The summary below is not a
substitute: the guide holds the patterns a signature has to follow, among them:
- Using the `register_command!` macro (recommended), and manual registration (fine-grained control)
- Generic Environment commands (library reusability)
- Passing the working directory or any relative query in as a default link argument
  (`dir: Key = query "-R-key/."`) — a command cannot read the cwd from its `Context`
- Waiting for dependencies from inside a command (`context.wait_for_dependency`)
- Best practices and examples

For macro syntax details, see `specs/reference/REGISTER_COMMAND_FSD.md`.

```rust
use liquers_macro::register_command;
use liquers_core::{state::State, error::Error, context::Context};

// 1. Define the function separately
fn greet(state: &State<Value>, greeting: String) -> Result<Value, Error> {
    let input = state.try_into_string()?;
    Ok(Value::from(format!("{}, {}!", greeting, input)))
}

// 2. Register using the macro DSL
let cr = env.get_mut_command_registry();
register_command!(cr, fn greet(state, greeting: String) -> result)?;

// Async command with default value
register_command!(cr, async fn async_greet(state, greeting: String = "Hello") -> result)?;

// With metadata
register_command!(cr,
    fn to_text(state, context) -> result
    label: "To text"
    doc: "Convert input state to string"
    filename: "text.txt"
)?;
```

**DSL Syntax Reference**:
- State parameter (first; only `context` may precede it): `state`, `value`, `text`, or omit entirely.
  Recognised when bare — `value: String` is an argument named `value`
- `context` - special parameter for execution context; not an argument, allowed at any position.
  Recommended last, or immediately before a `multiple` argument (Python `*args` parity)
- Parameters: `name: Type`, optionally `injected` **or** `multiple`, optionally `= default_value`,
  optionally `(label: "…", description: "…", gui: …)`
- `Option<T>` — optional: `T` is an integer width, `f32`/`f64` or `bool`, anything else is a compile
  error (for a string use `String = ""`). Omitted or empty → the default, else `None`;
  `Option<bool>` also reads `none`
- `multiple` — variadic: consumes every remaining action parameter. Requires a container type
  (`Vec<T>`); `ArgumentType` is derived from the element type; takes no default (it defaults to the
  empty list); must be the last argument that consumes a query parameter (`injected` arguments and
  `context` may follow)
- Default value types: string `"foo"`, bool `true`, int `42`, float `3.14`, query `query "path/to/query"`
- Return: `-> result` (returns `Result<V, Error>`) or `-> value` (returns `V`)
- Metadata: `label:`, `doc:`, `hint <key>: "…"` (a command-level hint; a key at most once), `namespace:`, `realm:`, `preset:`, `next:`, `filename:`, `volatile:`,
  `cached:` (`false` for a cheap command with a large output: it runs inline and its output is
  never kept as an intermediate), `payload:` (bare `required` / `none`; `required` also makes the command volatile), `expires:`
  (a string, checked when the command is registered), `version:` (`auto`, which needs
  `#[liquers_macro::command_version]` on the function; `now`, which changes on every start; a string;
  or an integer)

See examples in `liquers-lib/src/commands.rs` and `liquers-core/tests/async_hellow_world.rs`.

A command whose result is text assembled from other queries can be a **template command**: an
alias of `template/render` with the template link as its head, no Rust function needed
(`specs/guides/TEMPLATE_GUIDE.md` §3).

### Validating queries

Before putting a query into an example, a doc snippet or a test, check it with `liquers-validate`.
It parses the query and builds its plan without evaluating anything — no store is opened, no
command runs.

The `liquers-validate` skill (`.claude/skills/liquers-validate/`) wraps this: it bundles a digest
front-end that renders the resolved plan compactly, plus references for the output envelope,
recipe validation and registry overlays.

```bash
cargo run -p liquers-core --features cli --bin liquers-validate -- -- '<query>'
```

The `--` before the query is not optional in practice: Liquers resource queries begin with `-`
(`-R/data/x.csv`), which otherwise looks like a flag. The tool has no short flags for this reason.

It finds `specs/command_registry.yaml` by walking up from the working directory, so it validates
against the real command set with no setup. Useful variations:

| Need | Flag |
|---|---|
| Parse only, ignore the registry | `--no-registry` |
| A command that does not exist yet | `--command my_new_command` (accepts any arguments) |
| An environment with `default_namespaces:` configured | `--default-namespace pl` (repeatable) |
| A design that *changes* an existing signature | `--registry-file specs/command_registry.yaml --registry-file <proposal>.yaml --allow-overwrite` |
| A whole `recipes.yaml` | `--recipes recipes.yaml --cwd <folder>` |
| A pipeline (JSON or YAML file, or `-` for stdin) | `--pipeline p.yaml` |
| Build a query from shell arguments, no escaping | `--build R:data/x.csv A:filter 'P:12:30'` |
| Require a query form (a pipeline without one fails) | `--emit query` |
| Show each input as a pipeline | `--emit pipeline` |
| Many queries | positional list, or `--query-file -` (one per line, `#` comments skipped) |
| Less output | `--detail summary` |

Exit codes: **0** ok or warning · **1** a query failed · **2** the tool was invoked wrongly
(stdout is empty; read stderr).

**A clean result tells you what your query *means*, not that it is correct.** Both of these
validate:

```
-R/data/report.txt/-/to_text     ->  GetAsset[data, report.txt], Action{to_text}
-R/data/report.txt/to_text       ->  GetAsset[data, report.txt, to_text]
```

The second fetches a file *named* `to_text`: `-R/` consumes the rest of the string as a key
unless `/-/` starts a new segment. Compare the `encoded` field (or the plan's steps) against what
you meant. `encoded` works at parse level, with no registry.

### Maintaining `specs/command_registry.yaml`

The file is **generated — never edit it by hand**. It exists so query validation does not have to
link liquers-lib and its optional dependencies.

Regenerate whenever a `register_command!` signature changes, a command is added or removed, **or
the body of a command with `version: auto` changes** (its implementation version hashes the
function's tokens, so a code edit counts and a `//` comment does not):

```bash
cargo run -p liquers-lib --features cli --bin export-command-registry -- \
  --format yaml -o specs/command_registry.yaml
```

Then add a dated line inside the `# CHANGELOG-BEGIN` / `# CHANGELOG-END` markers — the exporter
carries that block over verbatim, and it is the only hand-maintained part of the file.

`cargo test -p liquers-lib --test registry_export` enforces this: it fails when the file no
longer matches the registered commands, comparing structures rather than file bytes, so
reformatting is not a failure but a changed argument list is. `committed_registry_is_fresh` checks
signatures and `committed_registry_impl_versions_are_fresh` checks each command's `impl_version`;
the latter also rejects `version: now` in an exported group, since a timestamp can never match a
committed file.

### Adding a Store Backend

**Read `specs/guides/STORE_IMPLEMENTATION_GUIDE.md` first** — it covers the decisions to make
before writing code, the capability model, and how to run the conformance suite against your store.
`specs/reference/STORE_SEMANTICS.md` is the contract it checks.

Configuration and construction live in `liquers-core`; only the backends live above it.

1. Implement `AsyncStore` — in `liquers-core/src/store.rs` if it belongs to core, otherwise in the
   crate that owns the backend (`liquers-store/src/`, `liquers-web/src/store/`)
2. Declare the store type: add a `StoreTypeInfo` to the factory that will build it, with its
   configuration arguments. Use `StoreTypeMap` for a set of plain types, or implement
   `StoreFactory` when you need a bespoke `resolve`
3. Make sure the factory is in the relevant `default_store_factory()` chain — order matters, first
   to resolve wins
4. Update `OPENDAL_STORE_TYPES` in `liquers-store/src/store_factory.rs` if OpenDAL-based, **and
   add the matching `services-<scheme>` feature** to `liquers-store/Cargo.toml` — a type with no
   service feature behind it is advertised but unconstructible, which
   `availability02_advertised_types_match_the_enabled_features` will fail on
5. **Implement data-only access** (`get_data`, `set_data`, `remove_data`, `listdir_data`,
   `data_facts`, `get_stored_metadata`, optionally `rename_data`, and an honest
   `data_capabilities`), so a mount of the store can take a `metadata` section and `read_only`
   can keep its reads from writing. The defaults refuse, and a `metadata` section on such a mount
   fails the build. See `specs/guides/STORE_IMPLEMENTATION_GUIDE.md` §4a; new handlers, storage
   models and write strategies are `specs/guides/STORE_CONFIG_GUIDE.md`
6. **Run the conformance suite against it.** Write a `Fixture` (usually `GenericFixture`), declare
   its `StoreCapabilities` honestly, and add a suite beside the others in
   `tests/store_conformance_CONF.rs` — plain, and under a `metadata` section like `A3`. A store
   that is not in the suite is a store nobody has checked. See
   `specs/guides/STORE_IMPLEMENTATION_GUIDE.md` §5
7. See `specs/reference/STORE_CONFIG_FSD.md` §"Building stores: the factory model"

### Adding a Value Type

**Four steps, not three — a type with no `TypeInfo` cannot be stored**, because the write path
refuses an identifier the registry does not contain.

1. Extend the `ExtValue` enum in `liquers-lib/src/value/mod.rs`, payload behind `Arc<T>`
2. Choose a type identifier: bare if Liquers owns the concept, otherwise `provider.LocalName`
3. Implement conversions in `ExtValueInterface` and serialization in `DefaultValueSerializer`
4. **Add a `TypeInfo` to `ExtValue::type_descriptions()`**, declaring the formats it can be written in

One identifier per variant, and one variant per identifier — everything that varies per instance
goes in `type_name`. A type whose identifier belongs to an *integration crate* instead of to the
value type (a JavaScript handle in `liquers-web`) cannot be in that static list: it extends the base
registry and passes it to the builder with `EnvironmentBuilder::with_type_registry` (or to
`new_with_type_registry`, when assembling an environment by hand).

See `specs/guides/TYPE_SYSTEM_GUIDE.md` for the whole procedure,
`specs/guides/LANGUAGE-INTEGRATION_GUIDE.md` §VALUE for the integration-owned case, and
`specs/reference/VALUE_TYPE_SYSTEM.md` for the model.
