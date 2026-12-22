---
id: PY-SYNC-COMMAND-RUNS-ON-AFTER-CANCEL
kind: issue
title: A cancelled sync Python command keeps running on its thread until it returns, unless it polls is_cancelled
status: draft
priority: P2
complexity: M
area: [py]
created: 2026-12-22
github:
---
## Problem

A sync Python command runs on a runtime blocking thread (`liquers-py/src/command.rs`,
`spawn_blocking`). When its asset is cancelled, the run's `tokio::select!` in
`AssetRef::run_with_future` (`liquers-core/src/assets.rs`) drops the command's future: the asset
ends `Cancelled` and its job slot is freed, but dropping a `JoinHandle` does not stop the thread.
The Python code runs on to the end unless it polls `context.is_cancelled()`, and its result is
discarded. Async (`async def`) commands are not affected: they get `asyncio.CancelledError` at the
next `await`.

## Impact

A superseded or cancelled long Python computation keeps a CPU core and competes for the GIL with
the run that replaced it, so the new result is slower to arrive although the slot was released.
This weakens `cancel-superseded-evaluations` for Python-heavy applications, and at exit it is the
command that `PY-EXIT-WITH-UNCANCELLABLE-COMMAND-CRASHES-BEFORE-3-14` has to wait for.

## Expected behaviour

A cancel interrupts a pure-Python sync command without its cooperation. Candidate: record the
calling thread's id when the call starts and, on cancel, call `PyThreadState_SetAsyncExc` with
`lq.CancelledError` for it. The interpreter raises it at the next bytecode boundary, so `finally`
blocks still run. Limits to document: it cannot interrupt a long call inside a C extension (a NumPy
kernel, a blocking socket read) until that call returns, and a bare `except:` can swallow it. A
killable alternative (commands in a subprocess pool) changes value passing and is a larger design.
Cooperative polling (`context.is_cancelled()`) stays the recommended pattern.

## Discovery

Orest's question in the `cancel-superseded-evaluations` design thread, 2026-12-22.
