---
id: LIVE-PREVIEW-STARTS-AN-EVALUATION-PER-SLIDER-STEP
kind: issue
title: An editor in Live preview starts one evaluation for every step of an egui slider drag
status: draft
priority: P2
complexity: S
area: [lib/ui, lib/egui]
created: 2026-12-22
github:
---
## Problem

An editor in Live preview (`liquers-lib/src/ui/editor/state.rs`, design `query-update-modes`)
starts a preview on every commit. An egui slider commits on every step of a drag, so one drag
starts a preview per step; `AppRunner::monitor_evaluation` (`liquers-lib/src/ui/runner.rs`) then
swaps the monitored preview and drops the old `AssetRef`, but the old evaluations keep running and
hold job slots. Web sliders commit on release and are not affected.

## Impact

In DPL (orest-d/dpl#40) a drag queues many previews of an expensive node; the result for the value
at rest waits for them. DPL's copy: DPL `specs/issues/LIQUERS-EDITOR-PREVIEW-HAS-NO-DEBOUNCE.md`.

## Expected behaviour

One preview for the value at rest: debounce Live preview (about 300 ms, the query console's
interval), or commit an egui slider on release. Whether the element also cancels the preview it
stops showing (`AssetRef::cancel`) is the element's explicit decision; core does not link elements
to evaluations.

## Discovery

Split from `SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED` on 2026-12-22, when Orest kept UI
behaviour out of that core design.
