# Phase 4: Implementation Plan — cancel-superseded-evaluations

## Overview

The work is all in `liquers-core`, in dependency order. Configuration and storage come first and
are inert on their own. Then the run's bookkeeping, still inert. Then the cascade's new branch,
which is the behaviour change, and its finalization counterpart. Tests follow each step, and the
documentation comes last. There are no prerequisites: the folded design is absorbed here, and no
preflight issue blocks.

## Progress

- [x] Step 1: configuration option, trait accessors and `DetachedRuns` — 81c56e1
- [x] Step 2: run bookkeeping on `AssetData` (`run_started`, `consumed`, `detached`) — 81c56e1
- [x] Step 3: supersession in the expiry cascade — 81c56e1
- [x] Step 4: detached finalization, and cancelling the detached run on a valid result — 81c56e1
- [x] Step 5: integration tests `stale_run_policy.rs` — 81c56e1
- [x] Step 6: documentation (references, guides, module docs, user guides) — docs commit

## Implementation Steps

### Step 1: configuration option, trait accessors and `DetachedRuns`
- Files / symbols:
  - `liquers-core/src/environment_builder.rs`: `AssetManagerOptions` (new field),
    `with_stale_run_cancel_window`, `DEFAULT_STALE_RUN_CANCEL_WINDOW_MS`, and a `stale_run_cancel_window()`
    reader on the options;
  - `liquers-core/src/assets.rs`: `DetachedRuns`; `AssetManager::stale_run_cancel_window` and
    `AssetManager::detached_runs` (defaults); `DefaultAssetManager` / `ImmediateAssetManager`
    (fields, `with_policies`, overrides).
- Change: as in Phase 2 Interfaces.
- Depends on: none.
- Proof: `cargo test -p liquers-core --lib stale_run_cancel_window_default_and_yaml
  detached_runs_hold_one_run_per_key`.
- Rollback: revert the commit; nothing reads the new state yet.

### Step 2: run bookkeeping on `AssetData`
- Files / symbols: `assets.rs` `AssetData` (fields and `new_ext` initialisation),
  `AssetData::set_status`, `AssetRef::record_dependency_on_asset`, `evaluate_recipe_outcome`
  (own recipe key), new `AssetRef::stale_run_facts` and `StaleRunFacts`, new
  `AssetRef::detach_for_replacement`.
- Change: record the run's start time and consumed keys; detaching closes the metadata saver and
  sets `detached` and `stale_dependency`.
- Depends on: none (parallel with Step 1).
- Proof: `cargo test -p liquers-core --lib` (no behaviour change; the existing suite passes).
- Rollback: revert; the fields are unused.

### Step 3: supersession in the expiry cascade
- Files / symbols: `assets.rs` `AssetManager::expire_dependencies_result` (default body), new
  `supersede_key_asset`.
- Change: for a mapped keyed dependent, call `supersede_key_asset` instead of
  `expire_without_cascade`. Non-keyed running dependents in `expired.assets` get the stale route
  (`note_stale_dependency` under their lock); the rest stay as today. The cascade never takes
  `key_mutation_lock`.
- Depends on: Steps 1, 2.
- Proof: tests `stale01`, `stale02`, `stale04`, `stale09`, `stale10`, `stale11`, `stale12` (Step 5
  writes them; run them as they land); `cargo test -p liquers-core` for regressions.
- Rollback: restore the old call site (one line); the recovery Phase 2 names.

### Step 4: detached finalization, and cancelling the detached run
- Files / symbols: `assets.rs` `complete_evaluation` (a detached asset takes the stale route and
  skips persistence, tracking and its cascade, then `detached_runs().remove_if`; a keyed
  non-detached `Ready` takes and cancels the detached run); `DefaultAssetManager` /
  `ImmediateAssetManager` `set_binary`, `set_state`, `remove` (take and cancel the detached run).
- Depends on: Step 3.
- Proof: tests `stale03`, `stale05`, `stale06`, `stale07`, `stale08`.
- Rollback: revert; Step 3 alone with a window of one hour behaves as "always cancel".

### Step 5: integration tests
- Files: `liquers-core/tests/stale_run_policy.rs` (new), the twelve tests of Phase 3.
- Depends on: written alongside Steps 3–4.
- Proof: `cargo test -p liquers-core --test stale_run_policy`.
- Rollback: delete the file.

### Step 6: documentation
- Files: per Phase 2 Documentation Architecture, plus `affects_docs` in `DESIGN.md`.
- Depends on: Steps 1–5 (documents describe tested behaviour).
- Proof: `python3 scripts/docs_index.py --check`;
  `python3 scripts/check_api_docs.py liquers-core/src/assets.rs liquers-core/src/environment_builder.rs`;
  `cargo run -p liquers-docs -- check`.
- Rollback: revert the documentation commit.

## Testing Plan

During Steps 3–4, run `cargo test -p liquers-core --test stale_run_policy` after each change,
re-running only the failing tests while fixing them. At the end, run `cargo test -p liquers-core`
(lib and every integration test), `cargo test -p liquers-lib --lib --tests` (the UI runner
re-subscribes on `Removed`), and `bash scripts/check-build-matrix.sh` restricted to the
`liquers-core` and wasm32 rows if the full matrix does not fit the disk budget. No
`#[cfg(feature)]` changes, but `chrono` and `std::sync::Mutex` are used on wasm32.

## Rollback Plan

Revert the PR. Partial landing: Steps 1–2 are inert. With Step 3 but not 4, a detached run would
still persist, so Steps 3 and 4 land together in one commit if they are split for review.

## Documentation Updates

- `specs/reference/ASSETS.md`, `ASSET_LIFECYCLE.md`, `DEPENDENCIES_STATUS.md`,
  `ENVIRONMENT_CONFIG.md`; `specs/guides/ASSET_MANAGER_IMPLEMENTATION_GUIDE.md`,
  `COMMAND_DESIGN_GUIDE.md`: a `## History` row and a `reviewed:` bump each (§9.2).
- Module docs of `assets.rs` and `environment_builder.rs` (`API_DOCUMENTATION_GUIDE.md` §3: main
  components, related concepts), checked with `scripts/check_api_docs.py`.
- User guides: rust `07-assets.md`, python `08-environment.md` (`HISTORY.md` row, `reviewed:`).
- `specs/index.csv` / `index.md` / README blocks regenerated with `scripts/docs_index.py`. No
  `specs/command_registry.yaml` change (no command changes).

## Phase 5 Entry Criteria
- [x] Implementation finished and validated
- [ ] User and review comments answered
- [x] Documentation checkable against implemented and tested behaviour
