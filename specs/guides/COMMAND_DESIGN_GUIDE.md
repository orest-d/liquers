---
title: Command Design Guide
kind: guide
audience: internal
area: [core/commands]
reviewed: 2026-12-22
---
# Command Design Guide

How a command should behave once it is registered: what it can count on while it runs and what it
owes the asset it produces. Registration itself — the `register_command!` DSL, metadata, generic
environments — is in [`COMMAND_REGISTRATION_GUIDE.md`](COMMAND_REGISTRATION_GUIDE.md).

It covers cooperative cancellation (design: `specs/design/asset-cancellation-outcome/`) and when a
command should be an alias of another rather than an implementation of its own (design:
`specs/design/command-alias-contract/`).

## Cooperative cancellation

### What `cancel()` guarantees

`AssetRef::cancel()` (also `POST q/cancel`, `POST key/cancel` over HTTP) is a **request**, and it
is best-effort:

| Asset status when cancelled | Outcome |
|---|---|
| `Submitted` (queued, not started) | Ends `Cancelled` at once; the command is never invoked |
| `Processing` / `Partial`, async command suspended at an `.await` | The evaluation is dropped at that point; ends `Cancelled` |
| `Processing`, command still running synchronous code | Nothing can interrupt it. If it checks the request (below) it can stop; if it returns `Ok`, the asset ends ready and **is stored** as if no cancel had happened |
| `Dependencies` (waiting for a dependency) | This asset ends `Cancelled`; its dependencies carry on — they may be shared with other dependents |
| Already finished, `None` or `Recipe` | No change |

`cancel()` returns `Ok(())` in every case, whether or not it took effect, after waiting at most five
seconds for the run to finish (native; on wasm it returns immediately). Read the status afterwards
to learn the outcome. Subscribers see exactly one terminal status per run.

A completed run wins over a late cancel by design: cancelling exists to save work, not to throw
away work that is already done.

**Why polling matters in an interactive application.** The asset manager cancels a run whose
recipe or input changed while it ran, if the run is younger than the cancel time window
(`ASSETS.md` §A run that goes stale). A command that never checks is not interrupted: it runs to
its end, its result is discarded, and until then it holds a job slot that the current result may
be waiting for. A user who drags a slider through many values waits for all of them. A long loop
should call `context.check_cancelled()` (below) between units of work. A synchronous Python
command is in the same position (`PY-SYNC-COMMAND-RUNS-ON-AFTER-CANCEL`).

### Checking for cancellation in a command

Take `context` and check between units of work:

```rust
fn process_rows(state: &State<Value>, context: Context<E>) -> Result<Value, Error> {
    let mut out = String::new();
    for line in state.try_into_string()?.lines() {
        context.check_cancelled()?;      // Err(cause) once a cancel was requested
        out.push_str(&expensive(line));
    }
    Ok(Value::from(out))
}
register_command!(cr, fn process_rows(state, context) -> result)?;
```

- `context.is_cancelled() -> bool` — lock-free, cheap enough to call in a tight loop, from sync and
  async commands alike.
- `context.check_cancelled() -> Result<(), Error>` — `Err` with the request's cause, an
  `ErrorType::Cancelled` error whose `query` names the asset that was cancelled.

Check where the command could otherwise run for a long time: per row, per file, per request.

### Sync versus async commands

An **async** command is cancelled at its next `.await` without doing anything: the run stops polling
it. Code after that `.await` does not run, so do not leave external state half-written across an
`.await` that a cancel can land on.

A **sync** command blocks its worker thread for its entire run and cannot be stopped from outside.
It must check `is_cancelled()` itself or it will run to completion. A long sync command that never
checks makes `cancel()` time out after five seconds (it still returns `Ok`).

Cancellation takes effect at the next genuine suspension point of the whole evaluation. Once a
command has returned `Ok`, a pending request no longer drops the run until a later step that can
suspend (another command, or a read of an asset or resource) begins; then it applies again, at that
step's first suspension. So a command that returns `Ok` after the request is never undone by the
interpreter's own bookkeeping after it: when it is the last command, the result is installed and
stored, and this is not cancellable.

### Returning a cancellation

A command that returns an error with `ErrorType::Cancelled` ends its asset `Cancelled`, not `Error`,
whether or not a cancel was requested, and nothing is stored. Return the error from
`check_cancelled()` unchanged; to give up on your own, return `Error::cancelled("why")` — the asset's
key (or query) is filled into `query` when the error names none.

**Wrapping a cancellation in another error type turns it into a failure.** `?` propagates it
unchanged; `Error::from_error(ErrorType::General, e)` or a `format!` of it does not.

The cancelled asset records the cancellation in its metadata (`error_data`, with `is_error` false);
`State::value_error()` and asset info return it.

### Dependencies and cascade

A dependency waited for through the context (`context.get_dependency_state`,
`context.wait_for_dependency`) or by the recipe that ends `Cancelled` makes the wait return that
dependency's cancellation error, **unchanged**: its `query` still names the asset whose cancel was
requested, however deep the chain. Propagate it with `?` and this asset ends `Cancelled` too, with
one warning in its log: `Dependency <dep> was cancelled; root cause: <root>`.

To tolerate a cancelled dependency, handle it and return `Ok`; the asset then ends ready:

```rust
match context.get_dependency_state(&query).await {
    Ok(state) => Ok(Value::from(state.try_into_string()?)),
    Err(e) if e.is_cancelled() => Ok(Value::from("fallback")),
    Err(e) => Err(e),
}
```

A cascade runs upward only. Cancelling an asset never cancels its dependencies, and a shared
dependency's cancel reaches every asset waiting for it, including other clients'. When an asset's own
cancel was requested and a dependency is cancelled too, its own cancel is recorded as the cause and
no cascade warning is logged.

### Testing a cancellable command

A sync command blocks its worker thread, so a test that cancels it needs a multi-threaded runtime:
`#[tokio::test(flavor = "multi_thread", worker_threads = 4)]`. Wait for `Status::Processing`, call
`cancel()`, then assert the terminal status. See `liquers-core/tests/asset_cancellation.rs`.

## Aliases

An **alias** is a command without an implementation: a name and an argument interface bound to
another command — its target — with some of the target's leading arguments fixed. `ns-pl/head-10`
runs `pl/slice` with `offset = 0, length = 10`. How to register one is in
[`COMMAND_REGISTRATION_GUIDE.md`](COMMAND_REGISTRATION_GUIDE.md) §2 *Registering an alias*; the
exact contract is [`reference/COMMAND_ALIASES.md`](../reference/COMMAND_ALIASES.md).

### When to design a command as an alias

- **A convenience wrapper.** A general command plus a common, fixed choice of its leading arguments
  deserves its own name. `pl/head(n = 5)` is `pl/slice(offset = 0, length = n)`: one implementation,
  two names, and no chance of the two drifting apart. Write the general command first; add the
  convenient names as aliases of it.
- **A bridge.** Many declared commands are executed by one generic executor, and the head
  parameters say *which* thing to run: an alias of an executor whose heads name a script, a
  module function or a remote endpoint. The declared command keeps its own name and arguments; the
  bridge stays one registered implementation. When the integration can hold the callable itself,
  a closure per command is simpler: `liquers-py` registers each Python function as its own
  command whose closure owns it, and no executor command exists.

- **A template.** A command whose result is text assembled from other queries (a context pack, a
  report) is an alias of `template/render` with the template as its head link: the template is
  data, editable without a rebuild, and a dependency of every result
  ([`TEMPLATE_GUIDE.md`](TEMPLATE_GUIDE.md) §3). Write it in Rust when it computes rather than
  assembles.

### When not to

- **The behaviour differs, not only the arguments.** `rec/head` materializes its rows into a batch;
  `rec/slice` returns a view over the source. That is a different command, so `rec/head` is
  implemented, not aliased.
- **The target's arguments would need reordering, dropping or binding by name, or the command is
  several steps.** An alias passes the heads, then its own arguments, in order, to one command. Use
  a **pipeline command** instead (next section).
- **The target is itself an alias.** Aliases do not chain; point the new alias at the implementing
  command.

### Consequences to design for

- **The alias's arguments are its public interface.** Their names, labels and defaults are what
  users and recipes see (`n`, not `length`); recipe overrides use those names.
- **Behaviour flags come from the target.** Volatility, payload requirement, expiration and
  `cached: false` of the target always apply; an alias cannot hide them, and an alias may add
  `cached: false` of its own.
- **Errors name both.** A failure reports the target and adds *"(via alias 'pl/head')"*; the plan
  records the alias as the action's `origin`.
- **Caching follows the alias.** Results depend on the alias's metadata as well as the target's, so
  changing the alias's head or arguments recomputes them. Turning an existing command into an alias
  recomputes its cached results once.

### Alias, pipeline command or Rust

| The command | Design it as |
|---|---|
| is one other command with leading arguments fixed | an alias |
| is a fixed sequence of other commands, or binds arguments by name, or passes a list or map | a pipeline command ([`PIPELINE_GUIDE.md`](PIPELINE_GUIDE.md) §4) |
| assembles text from other queries | a template command (an alias of `template/render`) |
| computes, branches, or needs its own state or I/O | Rust (or a language binding's function) |

A pipeline command shares an alias's consequences above: its arguments are its public interface,
the steps' behaviour flags (volatility, payload, expiration) fold into it, errors name it
(*"(in pipeline command 'sales/top')"*) and editing its body recomputes cached results. Unlike an
alias, its result is cached only as a whole: nothing inside the body is kept as an intermediate.

## Outputs not worth keeping: `cached: false`

Every value a query produces is kept for reuse by default — and, because a cut predecessor is
evaluated as its own asset, so is every prefix of the chain. That is right for an expensive
command and wasteful for a **cheap command with a large output**: selecting columns, filtering,
renaming, a lossless conversion. Each such step keeps another copy of a large frame that nobody
asks for twice.

Declare such a command `cached: false`. Its output is then never kept as an intermediate: the plan
runs it inline after the nearest kept prefix, so `src/parse/select/describe` with `select`
uncached keeps the parsed frame and the description, and recomputes the selection — cheaply —
inside each consumer. A non-keyed query ending with it is not kept either.

- **Do** declare it for cheap, deterministic, large-output commands.
- **Do not** declare it for a command that is expensive, or whose output is small; and never as a
  substitute for `volatile` — an uncached command is still pure, and its consumers are cached
  normally. `cached: false` is about memory, `volatile` about correctness.
- It does not override a recipe: a recipe ending with the command still keeps its own keyed result
  under its caching strategy.

**Volatility of what a command reads.** A command that evaluates queries through its `Context`
(`get_dependency_state`, `submit`, `evaluate`, `apply`, `apply_ad_hoc`) does not declare
`volatile` for its inputs' sake: when any of them is volatile, its result is volatile
automatically. Declare `volatile` only when the command itself is nondeterministic, or call
`context.set_volatile("reason")` when it decides so while running (`design/runtime-volatility`).

Registration: [`COMMAND_REGISTRATION_GUIDE.md`](COMMAND_REGISTRATION_GUIDE.md) §*Commands whose
output is not worth keeping*.

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-22 | §Cooperative cancellation: why a long command polls (superseded runs hold a job slot). | phase-5, `design/cancel-superseded-evaluations/` |
| 2026-11-04 | §Aliases: alias, pipeline command or Rust. | phase-5, `design/composite-command-definition/` |
| 2026-10-27 | §Sync versus async: a command's `Ok` return commits the run until the next step that can suspend. | `design/cancel-point-of-no-return/` (`CANCEL-CAN-OVERTAKE-A-RETURNED-COMMAND`) |
| 2026-10-18 | "When to design a command as an alias", *A bridge*: `liquers-py` no longer aliases a `pycall` command; it registers a closure per Python function. | `design/liquers-py/` (phase-5) |
| 2026-10-17 | Added: a command does not declare `volatile` for the volatility of the queries it reads; `Context::set_volatile`. | `design/runtime-volatility` |
| 2026-10-17 | §Aliases: a template command (an alias of `template/render`) for text assembled from queries. | `design/liquers-mustache/` |
| 2026-10-10 | New §Outputs not worth keeping: when to declare `cached: false` and when not; aliases inherit the target's flag. | phase-5, `design/plan-policy/` |
| 2026-10-10 | New §Aliases: what an alias is, when to use one (convenience wrapper, bridge), when not to, and the design consequences. Introduction no longer limited to cancellation. | phase-5, `design/command-alias-contract/` |
| 2026-10-09 | Created: cooperative cancellation — what `cancel()` guarantees, `is_cancelled` / `check_cancelled`, sync vs async commands, returning and propagating `Error::cancelled`, cascade through dependencies, testing. | phase-5, `design/asset-cancellation-outcome/` |
