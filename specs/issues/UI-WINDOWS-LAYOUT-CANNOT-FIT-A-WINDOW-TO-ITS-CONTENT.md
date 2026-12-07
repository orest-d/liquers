---
id: UI-WINDOWS-LAYOUT-CANNOT-FIT-A-WINDOW-TO-ITS-CONTENT
kind: issue
title: A windows layout cannot fit a window to its content
status: closed
priority: P2
complexity: S
area: [lib/ui, lib/egui]
design: 
created: 2026-12-07
github:
---
## Problem

A `windows` layout (`LayoutSpec::Windows`, `liquers-lib/src/ui/widgets/ui_spec_element.rs`)
draws each child in an `egui::Window` with egui's defaults: resizable, starting at 320 × 128
points whatever the child holds. An element whose size is its content (a tool palette, a small
fixed dialog) had no way to ask for a window of exactly its size that the user cannot resize. DPL
needed this for its command palette: a grid of buttons whose window should be just large enough
to show them all.

## Impact

Such a window opens too large or too small and can be dragged to a size that hides buttons or
leaves empty space. There was no workaround short of drawing the window in the application.

## Expected behaviour

An element can declare that its window fits its content; the `windows` layout then draws that
window `auto_sized` (not resizable, growing and shrinking with the content). In the browser the
windows of a `windows` layout already take their content's size and have no resize handle.

## Resolution

`UIElement::fits_window_to_content()` (default `false`), honoured by the egui rendering of the
`windows` layout with `egui::Window::auto_sized()`. Test:
`ui_spec_element::tests::a_fitting_child_window_takes_its_content_size` (a 100 × 40 child: the
fitting window is under 140 points wide, the default one over 300). Requested by DPL's palette
(orest-d/dpl, palette follow-up of 2026-12-07).

## Discovery

DPL's command palette window kept egui's default size.
