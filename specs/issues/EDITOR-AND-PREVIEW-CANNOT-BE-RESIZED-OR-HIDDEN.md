---
id: EDITOR-AND-PREVIEW-CANNOT-BE-RESIZED-OR-HIDDEN
kind: feature
title: An editor shown with its value preview cannot be resized against it, and neither side can be hidden
status: closed
priority: P3
complexity: M
area: [lib/ui, lib/egui]
design: editor-preview-split
created: 2026-12-06
github:
---
## Problem

Where a query editor is shown together with the value it previews, the two cannot be traded
against each other:

- `EditorElement` (`liquers-lib/src/ui/editor/element.rs`, `show_in_egui` / `render_web`) draws
  the preview of an editor that follows no view (`lui/query_editor-preview`, AC-17 of
  `query-update-modes`) *below* the editor, at whatever height the value needs. There is no
  boundary to drag and no way to hide either part.
- `QueryConsoleElement` (`liquers-lib/src/ui/widgets/query_console_element.rs`) puts its editor
  in a resizable right `egui::Panel` that the pencil button shows and hides, but the value side
  cannot be hidden, the width is not kept with the element, and the browser column has a fixed
  width (`.lq-qc-editor{flex:0 0 340px}`).

## Impact

A large table or image preview pushes the editor out of sight, and a long pipeline in Advanced
mode leaves no room for the preview. A user who only wants to edit, or only to look, cannot give
one side the whole area.

## Expected behaviour

Editor and preview side by side (or stacked), separated by a draggable boundary, each side
toggleable like an egui panel; the size and visibility kept with the element; the same in the
browser.

## Resolution

2026-12-06: implemented by design `editor-preview-split` (PR #295): `SplitLayout` and the egui and
browser split, used by the standalone editor's own preview and the query console, each pane with
a toggle, layout and visibility saved with the element.
