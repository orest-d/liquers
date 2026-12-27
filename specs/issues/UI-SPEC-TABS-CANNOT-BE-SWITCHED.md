---
id: UI-SPEC-TABS-CANNOT-BE-SWITCHED
kind: issue
title: Clicking a tab of a UI-spec tabs layout in egui does not select it
status: draft
priority: P2
complexity: S
area: [lib/ui, lib/egui]
created: 2026-12-27
github:
---
## Problem

`UISpecElement::show_in_egui` (`liquers-lib/src/ui/widgets/ui_spec_element.rs`) draws the tab bar of
`LayoutSpec::Tabs { selected }` with `selectable_label` and discards the response (`let _ = …`).
Nothing in the file writes `selected` after the spec is parsed, so the tab named in the spec is the
only one that can ever be shown.

Two smaller faults are visible in the same branch: the selected child is taken out of `AppState`
before the bar is drawn, so the bar may have no label for the selected tab; and the bar, the
separator and the child are placed inside one `ui.horizontal`, side by side.

Found by reading the code while listing the egui elements the UI redesign needs; not reproduced in a
running window.

## Expected behaviour

A click on a tab selects it, the selection is kept in the element's state, every tab shows its
title, and the bar is above the content.
