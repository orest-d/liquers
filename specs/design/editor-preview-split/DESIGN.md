---
id: EDITOR-PREVIEW-SPLIT
kind: design
title: An editor and its value preview separated by a draggable boundary, each side toggleable
form: compact
workflow: liquers-project
status: in_review
phase: high-level
area: [lib/ui, lib/egui]
issues: [EDITOR-AND-PREVIEW-CANNOT-BE-RESIZED-OR-HIDDEN]
gh_pr: [295]
affects_docs: [reference/UI_INTERFACE_FSD.md]
created: 2026-12-06
---
# An editor and its value preview separated by a draggable boundary, each side toggleable

Wherever a query editor is shown together with the value it previews, the two get one shared
layout: two panes with a boundary the user drags, and a toggle for each pane that shows or hides
it, as egui's resizable panels do. Size and visibility are kept with the element.

- **2026-12-06** Phase 1 from Orest's request: "The recipe-action editor when displayed with a
  viewer/value preview, they should be separated by a sliding boundary and toggle-able (as egui
  panels)." Checked where an editor and a value are drawn together today: the standalone
  editor's own preview (stacked below, no boundary, nothing to hide), the query console (editor
  in a resizable right `egui::Panel` toggled by the pencil, value side always shown, browser
  column fixed at 340 px). The recipe form windows have no preview at all
  (`ui/recipes/form.rs` drops `EditorEffect::Preview`); see open question 3.

## Phase 1: High-Level Design

### Purpose

One reusable split layout (egui, and its browser counterpart) for "editor + value", used by
`EditorElement` and `QueryConsoleElement`, and public so a host that composes an editor with its
own viewer (the DPL workbench: `EditorElement` + mesh viewport) can use it too.

### Problem Example

`-R-key/reports/recipes.yaml/-/ns-acc/accessor/recipe-0/query/ns-lui/query_editor-preview`
opens a query editor in Live preview on a recipe whose result is a 2 000-row table.

- **Today:** each edit shows the preview table *under* the editor, as tall as the table. In
  Advanced mode with five cards the preview starts below the window's bottom edge; the user
  scrolls between the field they edit and the result. Neither part can be hidden or shrunk.
- **Wanted:** the editor and the preview sit side by side with a boundary between them; dragging
  it gives the table more room; a toggle hides the editor to look at the full table, another
  hides the preview to edit with the whole width; the element remembers both.

### Scope and Acceptance Criteria

- **AC-1** Standalone editor: editor and preview split (the problem example)
  WHEN an `EditorElement` that follows no view shows a preview (egui)
  THEN the editor and the preview are two panes separated by a draggable boundary, each scrolling
  on its own, instead of the preview stacked below the editor.
- **AC-2** Dragging resizes and is clamped
  WHEN the user drags the boundary
  THEN the panes are resized, neither below a minimum size; a window too small for both minimums
  keeps the editor's minimum and gives the rest to the preview.
- **AC-3** Each side toggleable
  WHEN the user turns a pane's toggle off
  THEN that pane is hidden and the other takes the whole area; turning it on restores the
  previous size. The last visible pane cannot be hidden (its toggle is disabled).
- **AC-4** Query console uses the same layout
  WHEN the query console shows its editor (the pencil)
  THEN editor and value are the same split as AC-1 to AC-3, the value side gaining a toggle; with
  the pencil off the console looks as it does today.
- **AC-5** Kept with the element
  WHEN an element whose sizes or visibility were changed is serialized and loaded again
  THEN it keeps them; an element saved before this change loads with both panes shown and the
  default size.
- **AC-6** Browser
  WHEN the same elements are rendered in the browser
  THEN the panes and toggles are there, the boundary can be dragged, and the size survives the
  next re-render (the element learns it through a UI event).
- **AC-7** Reusable by a host
  WHEN Rust code draws an editor next to a viewer of its own (egui)
  THEN it can use the same split widget, with its state stored wherever the host likes.
- **AC-8** No preview yet
  WHEN a standalone editor in Live preview has no preview to show (nothing edited yet, or the
  preview ended after ✓ or Revert)
  THEN the editor takes the whole area and the preview pane comes back with the next preview, at
  its kept size (see open question 2).

Out of scope: a preview in the recipe form windows (open question 3); a `split` layout in UI
specs (open question 4); the DPL workbench itself (it can adopt AC-7 in its own repository).

### Language Integration

Not a new capability in `LANGUAGE-INTEGRATION_GUIDE.md`'s sense: a layout of existing Rust UI
elements. Guide unchanged. Python (`liquers-py`): **not needed**, it builds UI models but draws
nothing. JavaScript (`liquers-web`): **in scope** only as far as the browser renderer of these
elements is concerned (AC-6): markup and CSS in `liquers-lib/src/ui/web/`, plus the drag handling
in the browser runtime; no new binding or type stub.

### Documentation Intent

- Reference: `reference/UI_INTERFACE_FSD.md` §Editors (the split, toggles, what is saved).
- API docs: `liquers-lib/src/ui/editor/mod.rs`, `liquers-lib/src/ui/widgets/query_console_element.rs`
  and the module of the new egui split widget (an executed example).
- User guides: `docs/guides/_shared/ui-editors.md` (one paragraph, included by chapter 11 of all
  three guides).

### Open Questions

1. **Arrangement.** Recommended: side by side, editor on the left and value on the right, for
   both elements (the console's editor moves from right to left, matching "Edit → see");
   a `side` setting (left / right / top / bottom) on the element, Rust only. Alternative: keep
   each element's current place (console editor right, standalone preview below).
2. **The preview pane when there is no preview (AC-8).** Recommended: hidden until a preview
   comes, as now. Alternative: always there, showing the last preview dimmed or a "No preview"
   placeholder, so the boundary never jumps.
3. **Recipe windows.** They show no preview today, so there is nothing to split. Recommended:
   out of scope; file `RECIPE-FORM-HAS-NO-PREVIEW` (Live preview in the recipe form, then this
   layout). Alternative: add the preview here, which makes the design `L`.
4. **UI specs.** Recommended: later, as `LAYOUT-SPEC-HAS-NO-SPLIT` (a `split` layout of two
   children with the same widget). Alternative: include it now.
5. **Toggles' place.** Recommended: two small icon toggles (pencil for the editor, eye for the
   value) in the element's toolbar; the console already has the pencil, the standalone editor
   gains a thin header strip. Alternative: a collapsed pane leaves a thin clickable edge, like a
   collapsed egui side panel.
6. **Command arguments.** Recommended: none; visibility and size come from the UI and Rust
   builders, saved with the element. Alternative: `lui/query_editor` arguments for the side and
   initial visibility.
