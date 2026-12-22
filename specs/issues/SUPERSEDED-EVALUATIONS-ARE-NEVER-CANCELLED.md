---
id: SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED
kind: issue
title: A keyed asset whose recipe or input changes while it runs keeps serving the stale run
status: closed
priority: P1
complexity: L
area: [core/assets]
design: cancel-superseded-evaluations
created: 2026-12-22
github:
---
## Problem

When the recipe version of a keyed asset changes, or a dependency its run read is expired, while
the asset is in flight, `liquers-core` does not act on it:

- `register_recipe_version` (`liquers-core/src/assets.rs`) expires the dependents of
  `-R-recipe/<key>`, including the key itself, but `expire_dependencies_result` ignores the refusal
  an in-flight asset returns (`CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED`).
- `AssetManager::get(key)` returns the in-flight asset, so every new request for the key waits for
  the run of the old recipe; only after it ends `Expired` (caught at finalization) does a `get`
  start a run with the current recipe.
- Nothing ever cancels the stale run, so it also holds a job slot (four by default) that the
  current run waits for.

There is no policy for the choice between cancelling the stale run (cheap if it just started; the
right thing for interactive edits) and letting it finish (an expensive run near its end may be
worth keeping, as long as it can never replace a valid result).

## Impact

Measured in DPL (2026-12-22, orest-d/dpl#40, 4 cores): changing a node parameter 30 → 40 → 50 → 24
in quick succession showed the result for 24 after 53 s, because the runs for 30, 40 and 50 ran to
the end first. Workaround: change one value and wait for its result before changing the next.

## Expected behaviour

A change of recipe or input expires a running keyed asset at once: the next `get` starts a run with
the current recipe. The stale run is cancelled if it started less than a configurable cancel time
window ago (default 10 s), otherwise allowed to finish as `Expired` without writing anything, and
cancelled once a current run finishes. A key never has more than two runs at a time.

## Discovery

DPL thread "Find freezes and node errors in egui" (DPL PR orest-d/dpl#40), 2026-12-22; reshaped by
Orest the same day (the recipe update event and the cancel-or-finish policy are core; UI
cancellation is not). UI-side parts: `LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP`. Quit:
`environment-orderly-shutdown`.

## Resolution

Fixed by `cancel-superseded-evaluations` (2026-12-22): a recipe or input change supersedes a running keyed asset that read it; the stale-run policy cancels it inside `stale_run_cancel_window_ms` or lets it finish `Expired` without writing.
