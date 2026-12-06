---
id: LAYOUT-SPEC-HAS-NO-SPLIT
kind: feature
title: A UI spec cannot lay out two elements with a draggable boundary between them
status: draft
priority: P3
complexity: S
area: [lib/ui, lib/egui]
created: 2026-12-06
github:
---
## Problem

`LayoutSpec` (`liquers-lib/src/ui/widgets/ui_spec_element.rs`) offers `horizontal`, `vertical`,
`grid`, `tabs` and `windows`. None lets the user resize two children against each other or hide
one of them, so an editor and a viewer composed in a UI spec cannot be arranged the way the
editor's own preview is after design `editor-preview-split`.

## Expected behaviour

A `split` layout of two children (side and initial size in the spec) drawn with the split widget
of `editor-preview-split`: a draggable boundary and a toggle for each child, in egui and in the
browser.
