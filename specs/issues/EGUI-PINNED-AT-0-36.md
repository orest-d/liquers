---
id: EGUI-PINNED-AT-0-36
kind: feature
title: liquers-lib is on egui 0.36 while add-on crates have moved to 0.38
status: draft
priority: P2
complexity: M
area: [lib/egui]
created: 2026-12-27
github:
---
## Problem

`liquers-lib` depends on egui, eframe and egui_extras 0.36, egui_plot 0.37, egui_commonmark 0.25 and
egui-phosphor 0.14. The current versions are egui 0.38.1, egui_plot 0.39, egui_commonmark 0.27 and
egui-phosphor 0.15 (crates.io index, 2026-12-27). All must move together, so that there is one egui
in the build. Applications that write egui code against Liquers, such as DPL, must follow.

## Impact

Crates that support only the current egui cannot be used. The case at hand is `egui_dockspace`, the
candidate for docking in `specs/design/general-widget-library/`, which needs egui 0.38.

## Expected behaviour

`liquers-lib` builds and passes its tests on the current egui, with its add-ons at matching versions.

## Discovery

Writing the requirements of the general-purpose widget library, 2026-12-27.
