---
id: GENERAL-WIDGET-LIBRARY
kind: design
title: Requirements for a general-purpose widget library outside Liquers (docking, palette, drum slider, check boxes, radio buttons, tabs)
workflow: liquers-project
status: draft
phase: high-level
area: [lib/egui, lib/ui, web]
issues: []
affects_docs: []
created: 2026-12-27
---
# General-purpose widget library

Orest (2026-12-27) plans a separate repository with general UI elements that do not depend on
Liquers. The needs come from Liquers and from DPL (`orest-d/dpl`), an application built on Liquers.
This folder collects and refines the requirements until that repository exists; then the document
moves there and this folder keeps the Liquers side.

- [Requirements](./requirements.md): the elements, what each must do, and which parts are neutral,
  egui-specific, web-specific and Liquers-specific.

Nothing here is approved or implemented. Related: the umbrella design
[`ui-redesign`](../ui-redesign/), whose egui frontend (its D6) would be the main user of the library.

## Status

- [x] First version of the requirements, 2026-12-27
- [ ] Open questions answered by Orest ([§11](./requirements.md#11-open-questions))
- [ ] Docking trial (§4.4) done
- [ ] Repository created and the document moved
