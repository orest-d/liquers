---
id: A-STUCK-DETACHED-RUN-BLOCKS-NEWER-STALE-RUNS
kind: issue
title: A detached stale run that never finishes makes every later stale run of its key be cancelled
status: draft
priority: P3
complexity: M
area: [core/assets]
created: 2026-12-22
github:
---
## Problem

Under the stale-run policy of `cancel-superseded-evaluations` (AC-4, AC-5), a keyed asset has at
most one detached run (a stale run past the cancel time window, allowed to finish `Expired`). When
the key goes stale again, the newer stale run is cancelled and the detached one is kept, because it
has the best chance to produce a result. A detached run can be stuck (a network wait that never
returns, a command that never polls), and then every later stale run of that key is cancelled in
its favour, however long it has been running, until a current run finishes `Ready` (AC-6) or the
environment shuts down.

## Impact

Accepted by Orest as a limitation of the first version (2026-12-22). A key whose current run keeps
going stale before it finishes (frequent edits of a slow recipe) never keeps a stale result while a
stuck detached run holds the slot; the current run still starts and is not delayed by it beyond the
job slot it holds.

## Expected behaviour

A detached run that is evidently stuck (no progress for a while, or older than a limit) gives way to
the newer stale run, or is cancelled. Needs a decision on what "stuck" means; a command timeout
would cover it more generally.

## Discovery

Open question 5 of `cancel-superseded-evaluations` Phase 1, 2026-12-22.
