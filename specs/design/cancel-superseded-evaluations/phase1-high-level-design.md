# Phase 1: High-Level Design — cancel superseded evaluations

## Purpose

An interactive application built on Liquers (DPL, any `liquers-lib` UI) changes a parameter and
expects the new result promptly. Today every evaluation started for an older value runs to the
end, holds a job slot, and delays the newest result and Quit. Liquers already knows how to cancel
a run (`asset-cancellation-outcome`); this design decides **who asks for it, and when**: when an
evaluation's result is no longer wanted by anyone.

## Problem Example

DPL, "Gyroid in a blob" example, egui, 4 cores. The user changes the number of prisms in the
node's query and presses ✓, four times in quick succession: 30 → 40 → 50 → 24. Each change
starts a preview (ad-hoc asset, `AppRunner::handle_preview`) and a stored evaluation of the node's
key (the recipe was written).

Today: the runner swaps the monitored preview and drops the old `AssetRef`; nothing cancels it.
The keyed evaluations of 40 and 50 are not cancelled either: Liquers logged them going from
`Processing` to `Expired` at the end of their runs (the recipe change's cascade is refused for an
in-flight asset, `CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED`). The job queue runs four jobs at a time, so the
superseded jobs hold every slot and the jobs for 24 wait `Submitted`. The mesh for 24 appears
after **53 s**; Quit then waits **32–36 s**, because dropping the runtime waits for the running
commands.

Should be: when 40 replaces 30, the preview for 30 and the stored run for 30 are asked to stop,
and so on; each superseded run ends at its command's next cancellation check and frees its slot.
The mesh for 24 appears in about the time it takes on its own (≈ 20 s in a debug build); Quit
cancels what runs and exits within about a second.

## Scope and Acceptance Criteria

- **AC-1** Superseded preview is cancelled
  WHEN a UI handle's preview or requested evaluation is replaced by a newer one, and nothing else
  waits for the old one
  THEN the old evaluation is asked to stop, ends `Cancelled` (or not at all, if it already
  finished), and its job slot goes to the next job as soon as its command stops
- **AC-2** A shared evaluation is kept
  WHEN the replaced evaluation is still monitored by another handle, or awaited by another
  evaluation as a dependency
  THEN it is not cancelled and finishes as today
- **AC-3** Removed element
  WHEN an element whose evaluation is still running is removed (window closed)
  THEN AC-1 applies to that evaluation, subject to AC-2
- **AC-4** A stale stored evaluation stops early
  WHEN the recipe or an input of a keyed asset changes while it is in flight
  THEN its run is asked to stop, ends `Expired` with a `StaleDependency` reason (the outcome
  `cascade-marks-in-flight-dependent-stale` recommends) without running to the end, nothing is
  stored, and the next `get` recomputes
- **AC-5** Slider drag is debounced
  WHEN an editor in Live preview receives many commits in quick succession (an egui slider drag)
  THEN one preview is started for the value at rest, about 300 ms after the last change (the
  query console's interval), not one per step
- **AC-6** Quit does not wait for superseded work
  WHEN the application quits while evaluations are running
  THEN they are cancelled and the application exits within about a second, given commands that
  check for cancellation
- **AC-7** Cooperative commands
  WHEN a cancelled command polls `Context::is_cancelled` (as the guide asks long loops to do)
  THEN it stops at its next check; a command that never checks still runs to the end, its result
  discarded, and the documentation says so

Non-goals: the web UI's immediate manager (nothing is in flight there to cancel;
`WEB-CANCELLATION-INERT`); interrupting a command that does not poll; changing what a cancelled
asset reports (`asset-cancellation-outcome` owns that); making DPL's geometry commands poll (DPL's
side, a DPL design that follows this one).

## Core Interactions

- **UI (`liquers-lib/src/ui/`)**: `AppRunner` cancels what a handle stops monitoring (AC-1–AC-3);
  `EditorState` debounces Live preview (AC-5); the egui and web front ends unchanged otherwise.
- **Assets (`liquers-core`)**: a way to tell whether anything else still waits for an asset
  (AC-2); the expiry cascade asks an in-flight dependent to stop (AC-4); an environment shutdown
  that cancels work in flight (AC-6).
- **Commands**: no signature changes; `COMMAND_DESIGN_GUIDE.md` says why polling matters (AC-7).

## Crate Placement

`liquers-core` (asset interest, cascade, shutdown) and `liquers-lib` (runner, editor debounce).
DPL picks the change up by re-pinning, makes its commands poll, and calls the shutdown on Quit.

## Language Integration

A behaviour fix, not a new feature: Python (`liquers-py`) and JavaScript (`liquers-web`) — not
needed. Python gains the core behaviour unchanged; `liquers-web` runs the immediate manager
(non-goal above). Integration guide: no change.

## Documentation Intent

- Reference: extend `specs/reference/ASSETS.md` (who cancels, interest, stale in-flight runs) and
  `specs/reference/UI_INTERFACE_FSD.md` (runner cancels superseded evaluations; editor debounce)
- Guide: extend `specs/guides/COMMAND_DESIGN_GUIDE.md` (a command that does not poll delays every
  newer result in an interactive application)
- Documents to update: `specs/reference/ASSET_LIFECYCLE.md` if AC-4 changes a transition
- API docs: `liquers-lib/src/ui/runner.rs`, `liquers-lib/src/ui/editor/state.rs`
- User guides: rust `07-assets.md` (cancellation section) and `05-commands.md` (polling); python
  and web none (no new surface)

## Open Questions

1. **Which superseded evaluations may the runner cancel?** Recommended: any it started (preview,
   pipeline, query request) that no other handle monitors and no other evaluation awaits (AC-2);
   a keyed asset is never cancelled by the runner, because others can `get` it later; a stale
   keyed run is stopped by AC-4 instead. Alternative: cancel only ad-hoc previews — simpler, but
   leaves a superseded query request running.
2. **AC-4 outcome.** Recommended: `Expired` with `StaleDependency`, i.e. adopt
   `cascade-marks-in-flight-dependent-stale`'s recommended outcome and add the cancel request to
   it. Alternative: `Cancelled` — a waiter then sees a cancellation rather than an expiry.
3. **Debounce or commit on release?** Recommended: a 300 ms debounce in `EditorState`, shared by
   both front ends, so a drag still previews when the user pauses. Alternative: egui sliders
   commit only when the drag stops (as web sliders already do) — no live feedback while dragging.
4. **Shutdown.** Recommended: implement the `Cancel` mode of `environment-orderly-shutdown`
   (Phases 1–4 written, not approved) as part of this work. Alternative: a minimal
   `cancel_all` on the manager, leaving that design untouched.

## Design Dependencies

- `cascade-marks-in-flight-dependent-stale` (in review, not implemented) — **requires** (AC-4):
  this design adds a cancel request to its mark.
- `environment-orderly-shutdown` (in review, not implemented) — **requires** (AC-6), its `Cancel`
  mode.
- `asset-cancellation-outcome`, `cancel-point-of-no-return` (complete) — reused unchanged.
- `WEB-CANCELLATION-INERT` — overlaps (weak): the same surface on wasm32, out of scope.

## References

- `SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED` (this design's issue)
- DPL `specs/issues/LIQUERS-EDITOR-PREVIEW-HAS-NO-DEBOUNCE.md`, DPL PR orest-d/dpl#40 (measurements)
- `specs/guides/COMMAND_DESIGN_GUIDE.md` (cooperative cancellation)
