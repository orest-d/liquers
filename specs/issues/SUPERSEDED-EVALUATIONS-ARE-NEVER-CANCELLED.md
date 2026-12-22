---
id: SUPERSEDED-EVALUATIONS-ARE-NEVER-CANCELLED
kind: issue
title: An evaluation whose result nobody will use any more is never cancelled, so newer results wait for it
status: draft
priority: P1
complexity: L
area: [lib/ui, core/assets]
design: cancel-superseded-evaluations
created: 2026-12-22
github:
---
## Problem

Liquers can cancel a running evaluation (`AssetRef::cancel`, `Context::is_cancelled`, design
`asset-cancellation-outcome`), but nothing asks for it when a result stops being wanted:

- `AppRunner::monitor_evaluation` (`liquers-lib/src/ui/runner.rs`) replaces what a handle monitors
  with a newer preview or request and drops the old `AssetRef`; the old evaluation runs on.
- An in-flight keyed asset whose recipe or input changes is not cancelled either: the cascade is
  refused for in-flight statuses (`CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED`) and the run
  only notices at finalization, finishing `Expired` after running to the end.
- The default job queue runs four jobs at a time (`DefaultAssetManager::new`), so superseded
  jobs hold the slots and the newest one waits in `Submitted`.
- Quitting drops the Tokio runtime, which waits for every command still running.

## Impact

Measured in DPL (2026-12-22, egui click tests on the "Gyroid in a blob" example, 4 cores):
changing a parameter 30 → 40 → 50 → 24 in quick succession showed the result for 24 after 53 s,
because the previews and stored evaluations for 40 and 50 ran to the end first; Quit then took
32–36 s. The UI thread stays responsive, but to the user the application looks frozen. Workaround:
change one value, then wait for it before changing the next. DPL's copy of the problem, with the
egui slider case: DPL `specs/issues/LIQUERS-EDITOR-PREVIEW-HAS-NO-DEBOUNCE.md` (P1).

## Expected behaviour

An evaluation whose result nothing will use any more is asked to stop, frees its job slot as soon
as its command notices, and the newest result appears in about the time it takes on its own.
Quit cancels what is running instead of waiting for it.

## Discovery

DPL thread "Find freezes and node errors in egui" (DPL PR orest-d/dpl#40), 2026-12-22. Overlap
(`references/overlap.md`): `cascade-marks-in-flight-dependent-stale` holds T3 (same change site,
`expire_dependencies_result`) for the keyed part only; `environment-orderly-shutdown` holds T4 for
the Quit part only. Neither covers superseded previews, so this gets its own design, which
requires both.
