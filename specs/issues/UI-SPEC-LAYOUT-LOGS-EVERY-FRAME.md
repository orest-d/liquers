---
id: UI-SPEC-LAYOUT-LOGS-EVERY-FRAME
kind: issue
title: A horizontal UI-spec layout writes two lines to stderr on every egui frame
status: draft
priority: P3
complexity: S
area: [lib/ui]
created: 2026-12-06
github:
---
## Problem

`UISpecElement::show_in_egui` (`liquers-lib/src/ui/widgets/ui_spec_element.rs`, the
`LayoutSpec::Horizontal` arm) calls `eprintln!("Rendering horizontal layout with {} children", …)`
and `eprintln!("Rendering child with handle {:?}", …)` for every child, every frame. An app with
a horizontal layout floods stderr at the frame rate.

## Expected behaviour

No diagnostic output from drawing; the two debug lines are removed (the vertical arm has none).
