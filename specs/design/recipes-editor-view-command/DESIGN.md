---
id: RECIPES-EDITOR-VIEW-COMMAND
kind: design
title: Let a host choose what the recipes editor's View runs on a node
form: compact
workflow: liquers-project
status: complete
area: [lib/ui]
issues: []
affects_docs: [reference/UI_INTERFACE_FSD.md]
created: 2026-12-22
---
# Let a host choose what the recipes editor's View runs on a node

Requested by Orest on 2026-12-22 in the DPL thread "Clean up menus, palette and View" (orest-d/dpl
design `menu-palette-cleanup`, decision D3, issue `PROJECT-NODE-VIEW-SHOWS-NO-3D-VIEW` there).
Orest said `proceed all` on that design at 14:40Z, which covers this upstream part.

## Phase 1: High-Level Design

### Purpose
The row menu's View of `RecipesElement` shows a node's value with `ns-lui/add-child`. A value
that is not a UI element is wrapped in `StateViewElement`, which can only print the type of a
foreign value. A host whose values need a command to be drawn (DPL: `view` builds a 3D view of a
`dpl.Mesh`) cannot get View to run it, although it can already choose the row click
(`with_open_command`, design `recipes-editor-open-action`).

### Problem Example
DPL's project window lists `torus.node` in `projects/demo`. View submits
`-R/projects/demo/torus.node/-/ns-lui/add-child`; egui shows *dpl value: dpl.Mesh*. Wanted: DPL
builds the panel `.with_view_command("dpl", "view")`, and View submits
`-R/projects/demo/torus.node/-/ns-dpl/view/q/ns-lui/add-child` (validated with
`liquers-validate --command view`), which shows DPL's 3D view.

### Scope and Acceptance Criteria
- **AC-1** No view command, no change
  - WHEN a `RecipesElement` has no view command
  - THEN View submits `-R/<folder>/<file>/-/ns-lui/add-child` as before
- **AC-2** View runs the view command
  - WHEN the element was built `.with_view_command(ns, name)`
  - THEN View submits `-R/<folder>/<file>/-/ns-<ns>/<name>/q/ns-lui/add-child`, in egui and in the
    browser (both go through `RecipesState::apply`)
- **AC-3** Saved with the element
  - WHEN the element is serialized and loaded
  - THEN the view command is kept; an element saved without one loads with none

### Design Readiness
Ready; no open questions. Language integration: not needed (Python and JavaScript hosts do not
build `RecipesElement` with builders; `lui/recipes_editor` is unchanged). User guides: none.
API docs: `liquers-lib/src/ui/recipes/element.rs` gains a method doc; the module doc is unchanged.

## Phase 2: Architecture
### Solution
A builder twin of `with_open_command`, reusing `OpenCommand` for the namespace and name.
*Rejected:* new `lui/recipes_editor` arguments (a signature change of a registered command, its
registry and every caller, for a setting only a Rust host uses); a per-type drawing hook on
`ForeignValue` (wider; DPL's view also needs the application's language).

### Changes
- `ui/recipes/state.rs`: `OpenCommand::value_query(key) -> String`
  (`-R/<key>/-/ns-<ns>/<name>`); `RecipesState::with_view_command(Option<OpenCommand>)`,
  `view_command()`; `RecipesCommand::View` uses it.
- `ui/recipes/element.rs`: field `view_command: Option<OpenCommand>` (`#[serde(default)]`),
  `RecipesElement::with_view_command(namespace, name)`, `view_command()`; `ensure_state` passes it.
- No new errors; synchronous; no command changes.
- `specs/reference/UI_INTERFACE_FSD.md` §Recipe editors: a *View command* paragraph.

### Risks
Two files, additive, default off. Certain.

## Phase 3: Examples and Tests
### Examples
The problem example.
### Tests
In `liquers-lib/src/ui/recipes/tests.rs`: `view_without_view_command_shows_the_value` (AC-1),
`view_with_view_command_runs_it_on_the_value` (AC-2), `view_command_survives_serialization`
(AC-3). Run: `cargo test -p liquers-lib --lib ui::recipes`.

## Phase 4: Implementation Plan
### Steps
- [x] 1. `state.rs`, `element.rs` — the view command — `cargo test -p liquers-lib --lib ui::recipes`
- [x] 2. `UI_INTERFACE_FSD.md` — View command paragraph, History row — `python3 scripts/docs_index.py --check`
### Validation
`cargo test -p liquers-lib --lib ui::recipes`; `python3 scripts/check_api_docs.py
liquers-lib/src/ui/recipes/element.rs`; the DPL project window's View in egui and in the browser
(orest-d/dpl design `menu-palette-cleanup`).

## Phase 5: Documentation
Built as approved. `UI_INTERFACE_FSD.md` reviewed: the View command paragraph added, History row,
`reviewed:` bumped. No issue in this repository; the DPL issue `PROJECT-NODE-VIEW-SHOWS-NO-3D-VIEW`
is closed by DPL's design. Nothing new discovered.
