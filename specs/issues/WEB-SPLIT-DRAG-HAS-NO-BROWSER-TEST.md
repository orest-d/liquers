---
id: WEB-SPLIT-DRAG-HAS-NO-BROWSER-TEST
kind: issue
title: Dragging the editor/preview boundary in the browser is not exercised by any test
status: draft
priority: P3
complexity: S
area: [lib/ui, web]
created: 2026-12-06
github:
---
## Problem

Design `editor-preview-split` added a pointer listener to the browser driver
(`liquers-lib/src/ui/web/app.rs`, `dispatch_split_pointer`): it moves `--lq-split-size` while the
pointer is down on a `.lq-split-handle` and sends `lq:split` with the size on release. Native
tests cover the markup (`split_html`) and the event (`SplitLayout::on_event`), and the wasm32
build compiles the listener, but no test drags a handle in a real browser.

## Expected behaviour

A Playwright case in `liquers-web/tests/e2e/` (or the `ui_spec_demo` suite) that mounts a query
console with its editor open, drags the handle, and checks that the editor pane's width changed
and survives the next re-render.
