---
id: VALUE-DISPLAY-DOC-EXAMPLE-FAILS
kind: issue
title: The value display's module example fails - a late snapshot of the old query is Settled, not Ignored
status: draft
priority: P3
complexity: S
area: [lib/ui]
design:
created: 2026-12-06
github:
---
## Problem

`cargo test -p liquers-lib --doc ui::widgets::value_display` fails on `main` (checked
2026-12-06 at 60fc878 plus unrelated changes): the module example of
`liquers-lib/src/ui/widgets/value_display.rs` (line 37) asserts that a snapshot of the
previous query arriving after a new request is `SnapshotOutcome::Ignored`, and
`ValueDisplay::on_snapshot` returns `Settled`.

## Impact

`cargo test --doc` is red for `liquers-lib`; either the example documents behaviour the display
no longer has, or the display shows a stale value from the old query.

## Expected behaviour

Decide which is right: a snapshot naming a query other than the one requested is ignored (the
example), or settles the display; fix the code or the example to match, and the reference
(`UI_INTERFACE_FSD.md` value display) with it.

## Discovery

Running the `ui::` doctests while implementing design `editor-query-form`, 2026-12-06.
