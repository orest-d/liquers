# Phase 1: High-Level Design — a keyed asset's run that goes stale

## Purpose

When the recipe of a keyed asset changes, or an input it read changes, while the asset is being
computed, the run in progress can no longer produce a current result. Today `liquers-core` lets it
run to the end and serves it to every new request for the key, so the current result waits for a
stale one. This design makes such a change an **event the asset manager acts on**: the key is
expired at once, a new `get` starts a run with the current recipe, and a **stale-run policy**
decides whether the old run is cancelled or allowed to finish as `Expired`.

This is a core design (`liquers-core`, asset manager). Whether a UI cancels the evaluations its
elements stop showing is a higher-level decision, out of scope here (Non-goals).

## Problem Example

Verified by reading HEAD (`7bc34eb`), and measured in DPL (orest-d/dpl#40, "Gyroid in a blob", 4
cores, debug build).

Key `scene/mesh.bin` has a recipe whose query depends on a parameter `prisms`. Computing it takes
about 20 s; its command polls `Context::is_cancelled`. The user writes the recipe four times in
quick succession, `prisms` = 30 → 40 → 50 → 24, and asks for `scene/mesh.bin` after each write.

Today:

1. The write of `recipes.yaml` reaches `register_recipe_version` (`assets.rs:2681`), which
   expires the dependents of `-R-recipe/scene/mesh.bin`, including the key itself. The key is
   `Processing`, so the expiry is refused and dropped.
2. `get(scene/mesh.bin)` (`assets.rs:10104`) finds the in-flight asset and returns it. The caller
   waits for the run of the **old** recipe.
3. That run ends `Expired` (`runtime-dependency-record-superseded-check` notices the changed
   recipe version at finalization) after running to the end. Only then does a `get` start a run
   for the current recipe.

In DPL the result for 24 appeared after 53 s, because the runs for 30, 40 and 50 (keyed asset and
previews) held the job slots first.

Should be, with the default cancel time window of 10 s:

- 30 → 40 within 10 s of the 30 run starting: the 30 run is cancelled; the 40 run starts.
- the 40 run has been going for 12 s when 50 arrives: it is past the window, so it is **detached**
  (keeps running, ends `Expired`, writes nothing to the store) and the 50 run starts.
- 24 arrives while the 40 run (detached) and the 50 run are both going: the key already has a run
  that is allowed to finish, so the 50 run is cancelled and the 24 run starts. At most two runs
  for the key exist at any time.
- the 24 run finishes `Ready` first: the detached 40 run is cancelled, so it can never stand for
  the key in place of the valid result.

## Scope and Acceptance Criteria

- **AC-1** A change is an event, also for a running asset
  WHEN the recipe version of key `K` changes, or a dependency `K`'s run has read is expired or
  gets a new version, while `K` is in `Dependencies`, `Processing` or `Partial`
  THEN `K` stops being served by that run: the next `get(K)` starts a new run with the current
  recipe and inputs, and the old run is handled by the stale-run policy (AC-2 to AC-5)
- **AC-2** Not started yet
  WHEN the stale asset is `None`, `Recipe` or `Submitted`
  THEN it keeps its place in the queue and, when it starts, resolves the current recipe and reads
  the current inputs, so it never produces an expired result. (Revised during implementation,
  2026-12-22: a keyed asset resolves its recipe only when its run starts, so a waiting job is not
  stale; cancelling it, as first written, would only lose its place.)
- **AC-3** Young run is cancelled
  WHEN the stale run started (`JobStarted`) less than the cancel time window ago
  THEN it is cancelled (`Cancelled`, `asset-cancellation-outcome`) and its job slot is freed as soon
  as its command stops
- **AC-4** Old run is allowed to finish
  WHEN the stale run started at least the cancel time window ago, and `K` has no other detached run
  THEN it is detached: unmapped from `K`, it keeps running, ends `Expired` with a
  `StaleDependency` reason, writes nothing to the store, and whoever holds its `AssetRef` can still
  read its value
- **AC-5** At most two runs per key
  WHEN `K` becomes stale again while it already has a detached run
  THEN the newer stale run is cancelled and the detached run keeps going (it is the one most likely
  to finish); `K` never has more than one detached run and one current run
- **AC-6** A valid result ends the detached run
  WHEN the current run of `K` finishes `Ready` (or `K` is set with `set` / `set_state`) while a
  detached run of `K` is going
  THEN the detached run is cancelled
- **AC-7** An expired run never replaces a valid result
  WHEN a detached run finishes, at any time
  THEN neither the store nor the manager's map entry for `K` changes
- **AC-8** Configurable window, owned by the asset manager
  WHEN the environment configuration sets the asset manager's cancel time window
  (`AssetManagerOptions`, next to `job_capacity`; default 10 s; `0` = always detach, never cancel)
  THEN the policy uses it for every key; a recipe cannot override it
- **AC-9** Both managers
  WHEN AC-1 to AC-7 run under the inline (`ImmediateEnvironment`) manager
  THEN the same outcome; a run there has no queue, so AC-2 does not arise
- **AC-10** A cascade reaches a running dependent (folded in from
  `cascade-marks-in-flight-dependent-stale`)
  WHEN an expiry cascade reaches a keyed dependent that is in flight, through a dependency its run
  has already read
  THEN on new content (`Updated`, `UpdatedInStore`, also transitively) the same as AC-1; on any
  other cause (a deadline, an explicit `expire`, an audit, a removal) the run takes the
  stale-dependency route and finishes `Expired`, so a dependency whose deadline is shorter than its
  dependent's run cannot cancel it over and over (revised during implementation, 2026-12-22);
  through a dependency the run has not read, nothing happens; a `Ready` or `Override` dependent is
  expired with a `Cascaded` reason, as today
- **AC-11** Commands that do not poll
  WHEN a cancelled command never polls `Context::is_cancelled`
  THEN it runs to the end and its result is discarded, as today; `COMMAND_DESIGN_GUIDE.md` says
  that such a command holds a job slot that a current result waits for

Non-goals:

- **UI behaviour.** Nothing links a UI element to an evaluation implicitly. Cancelling the
  evaluation an element stops showing (a superseded preview, a closed window) is a decision for
  the element, through the existing `AssetRef::cancel`; it is not implemented here. Debouncing
  Live preview is a `liquers-lib` matter, filed as `LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP`.
- **Non-keyed queries** (previews, ad-hoc queries). They have no recipe and nothing else asks for
  them by key; a caller that no longer wants one cancels it.
- **Quit / environment shutdown**: `environment-orderly-shutdown`.
- Interrupting a command that does not poll.

## Core Interactions

- **Assets (`liquers-core/src/assets.rs`)**: the expiry cascade, when it reaches a running keyed
  asset, applies the stale-run policy instead of being refused (AC-1); a per-key record of the
  detached run (AC-4 to AC-7); `get` and finalization honour it.
- **Recipes (`liquers-core/src/recipes.rs`)**: `register_recipe_version` stays the single place
  a recipe change enters the graph; no recipe field is added.
- **Configuration (`environment_builder.rs`, `AssetManagerOptions`)**: the asset manager's window,
  reachable from the configuration document like `job_capacity` (AC-8).
- **Commands**: no signature change.

## Crate Placement

`liquers-core` only. `liquers-lib`, `liquers-py` and DPL pick the behaviour up unchanged.

## Language Integration

A behaviour fix in core, not a new feature. Python (`liquers-py`): not needed, the behaviour comes
with core; the configuration field is read from the same document. JavaScript (`liquers-web`):
not needed, it uses the inline manager and gets AC-9 unchanged. Integration guide: no change.

## Documentation Intent

- Reference: `specs/reference/ASSETS.md` (stale-run policy, detached runs, at most two runs per
  key), `specs/reference/ASSET_LIFECYCLE.md` (a running asset can now leave the map),
  `specs/reference/DEPENDENCIES_STATUS.md` (a cascade to a running dependent), and the configuration reference for the window
- Guide: `specs/guides/COMMAND_DESIGN_GUIDE.md` (why a long command polls for cancellation)
- API docs: `liquers-core/src/assets.rs`, `liquers-core/src/environment_builder.rs`
- User guides: rust `07-assets.md` (cancellation, stale runs); python and web: the configuration
  field only, if their chapters list the asset-manager options

## Open Questions

None. Decided by Orest, 2026-12-22:

- **One policy for recipe and input changes.** Core sees input changes without a recipe change:
  the dependency manager records every dependency a keyed run reads (`DependencyRecord`), and
  `set` / `set_state` / `expire` of an input key cascades to its dependents
  (`expire_dependencies_result`). Such a cascade reaching a running keyed asset takes the same
  stale-run policy as a recipe change (AC-1, AC-10).
- **Fold in `cascade-marks-in-flight-dependent-stale`**: done (AC-10); that design is superseded.
- **Window**: environment configuration only, owned by the asset manager (AC-8).
- **The window counts from the start of the run**; a job that has not started is always cancelled
  and removed from the queue (AC-2).
- **A stuck detached run** keeps the newer stale runs from finishing (AC-5): an accepted limitation
  for now, filed as `A-STUCK-DETACHED-RUN-BLOCKS-NEWER-STALE-RUNS`.

## Design Dependencies

- `asset-cancellation-outcome`, `cancel-point-of-no-return` (complete): reused unchanged.
- `runtime-dependency-record-superseded-check` (complete): its finalization check stays as the
  safety net for a change that arrives during finalization.
- `cascade-marks-in-flight-dependent-stale`: **merged** into this design (AC-10), now superseded.
- `set_binary`'s replacement of an in-flight asset (`cancel_for_replacement`, `Removed`): the
  model for detaching (unmap, close the metadata saver).
- `environment-orderly-shutdown` (in review): independent; Quit is not part of this design.

## References

- `SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED` (this design's issue)
- DPL PR orest-d/dpl#40 (measurements), DPL `specs/issues/LIQUERS-EDITOR-PREVIEW-HAS-NO-DEBOUNCE.md`
- `specs/guides/COMMAND_DESIGN_GUIDE.md` (cooperative cancellation)
