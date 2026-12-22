# Phase 5: Documentation — cancel-superseded-evaluations

## Completion Preconditions

- [x] Implementation finished and validated (Validation below)
- [x] User comments answered (Orest's decisions of 2026-12-22, in Phase 1)
- [x] No review comments on PR #308 yet
- [x] Every Phase 4 step ticked

## Implementation Summary

A **stale-run policy** in `liquers-core`. When a running keyed asset is reached by new content at
something it has already read, the asset manager supersedes the run. New content means a new
version of its own recipe, or an `Updated` / `UpdatedInStore` cascade through a dependency it
waited for. The run is unmapped at once, so the next `get` starts a current run, and its
subscribers get `Removed`. A run younger than `AssetManagerOptions::stale_run_cancel_window_ms`
(default 10 000; `assets:` in the configuration document) is cancelled. An older one is
**detached**: it finishes `Expired` with `Direct { StaleDependency }` and writes, registers and
cascades nothing. Each manager keeps at most one detached run per key (`DetachedRuns`), so a
further change cancels the newer stale run instead. The key's next `Ready` result, or
`set_binary` / `set_state` / `remove`, cancels the detached run. Other expiry causes (deadline,
explicit, audit, removal) no longer have their cascade to a running dependent dropped: the run takes
the stale-dependency route (the folded `cascade-marks-in-flight-dependent-stale`).

Tested by `liquers-core/tests/stale_run_policy.rs` (twelve tests, both managers, every AC), the unit
tests `detached_runs_hold_one_run_per_key` and `stale_run_cancel_window_default_and_yaml`, and the
module doc example of `environment_builder.rs`. `cargo test -p liquers-core` (whole crate) and
`cargo test -p liquers-lib --lib --tests` pass.

## Conformance and Remaining Work

It conforms to Phases 1-2 as approved, with four revisions found while implementing. They are
recorded in Phase 1 (AC-2, AC-10) and in Phase 2 §Revisions during implementation:

1. **A waiting job is not cancelled** (AC-2). A keyed asset resolves its recipe and reads its inputs
   only when its run starts, so a `Submitted` job computes the current values. Orest's rule ("a
   submitted job is cancelled when it is known that it would produce expired results") never
   applies to it, and cancelling it would only cost its place in the queue.
2. **Only content changes supersede** (AC-10). Deadlines, explicit expiries, audits and removals mark
   the running dependent stale instead. Otherwise a dependency with a deadline shorter than its
   dependent's run would cancel that run forever, which is the loop the stale-dependency policy
   exists to prevent.
3. **"Read" means read.** The run's reads are recorded when a dependency is waited for, with its
   version, not when a record is scheduled. A planned input that has not been read yet will be read
   at its current version. A change supersedes the run only if the run read a known, different
   version. The first version of a key without stored metadata is registered by the run's own read,
   and is not a change.
4. **Recipe changes are compared directly** in `register_recipe_version`. The cascade cannot reach a
   running asset through its recipe edge, which is registered only at completion.

Omitted: nothing from the approved scope. Added: `DetachedRuns::all()`, for a shutdown. Remaining
work lives in the issues filed below; the design is complete once Orest accepts the revisions.

## Documentation Delivered


- Reference: `specs/reference/ASSETS.md` (new §A run that goes stale), `ASSET_LIFECYCLE.md`
  (§Routes into `Expired`), `DEPENDENCIES_STATUS.md` (§Current contract), `ENVIRONMENT_CONFIG.md`
  (`stale_run_cancel_window_ms`). History rows and `reviewed:` 2026-12-22.
- Guides: `ASSET_MANAGER_IMPLEMENTATION_GUIDE.md` (the two new provided accessors),
  `COMMAND_DESIGN_GUIDE.md` (why a long command polls). History rows and `reviewed:` 2026-12-22.
- `affects_docs` in `DESIGN.md` gains `ENVIRONMENT_CONFIG.md` and
  `ASSET_MANAGER_IMPLEMENTATION_GUIDE.md`.

### Module Docs

- `liquers-core/src/assets.rs`: *main components* (`DetachedRuns`) and *expiration* (the stale-run
  policy).
- `liquers-core/src/environment_builder.rs`: it had only its design notes. It gained *main
  components*, *where it is used*, *related concepts* and an executed example.
- `python3 scripts/check_api_docs.py` reports nothing for either file.

### User Guides

`docs_index.py chapters-for` listed ten chapters. The edited ones are rust `07-assets.md` §7.7 and
`08-environment.md` §8.3, and python `07-assets.md` §7.7 and `08-environment.md` §8.3, each with a
`HISTORY.md` row and `reviewed:`. The web chapters run the inline manager, whose evaluation ends
before a change can reach it (`WEB-CANCELLATION-INERT`), so they gain nothing. The remaining
chapters (stores, commands, serving) make no claim about runs in flight.
`cargo run -p liquers-docs -- check`: no errors.

### Language Integration

As decided in Phase 1, neither binding changes: Python reads the option from its configuration
document, and the web runs the inline manager. The Python limitation found here is filed below.

## Issues Filed

- Closed: `SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED`, `CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED`.
- Superseded design: `cascade-marks-in-flight-dependent-stale`.
- Filed during the work:
  - `LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP` (lib/ui, P2: the UI half Orest kept out of
    core);
  - `A-STUCK-DETACHED-RUN-BLOCKS-NEWER-STALE-RUNS` (P3, accepted limitation);
  - `PY-SYNC-COMMAND-RUNS-ON-AFTER-CANCEL` (py, P2: a sync Python command cannot be interrupted).
  None is eligible for automatic fixing: each needs a design decision.
- Note for `environment-orderly-shutdown`: its `Cancel` must also cancel `detached_runs().all()`
  (recorded in that design's dependencies).

## Important Learning

- A change reaches a running keyed asset by two routes, and the graph serves only one. Inputs come
  through edges registered at plan or wait time. The asset's own recipe does not: its edge is
  registered only at completion. Anything that must act during a run has to check the recipe
  separately.
- `Context::add_dependency` records planned dependencies as well as read ones. "What the run has
  read" needs its own record, written on the read.
- Integration tests that block worker threads must bound their gates. A failed assertion otherwise
  leaves a blocked worker, and the runtime's drop hangs the whole test binary.

## Validation

- `cargo test -p liquers-core --no-fail-fast`: every suite passes, including `stale_run_policy`
  (12/12, run four times without a failure).
- `cargo test -p liquers-lib --lib --tests`: passes.
- `cargo test -p liquers-core --doc environment_builder`: the module example runs.
- `python3 scripts/docs_index.py --check`, `python3 scripts/check_api_docs.py` on both modules, and
  `cargo run -p liquers-docs -- check`: no errors.
- `cargo check -p liquers-core --target wasm32-unknown-unknown`: builds. The new code uses `chrono`
  for the run's start, not `std::time::Instant`. The full `scripts/check-build-matrix.sh` was not
  run, because no `cfg(feature)` or optional dependency changed.
