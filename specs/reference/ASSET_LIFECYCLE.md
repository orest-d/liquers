---
title: Asset Evaluation — Flows and Public Surface
kind: reference
audience: internal
area: [core/assets]
reviewed: 2026-12-22
---
# Asset Evaluation — Flows and Public Surface

## Overview

How a query becomes a value: what the public surface is, which methods survive and how they relate,
what happens step by step, and **why** evaluations differ from one another when there is only one
evaluation path.

This document replaces the former "Asset Lifecycle — Comprehensive Map", whose stated purpose was
to catalogue duplication between `Context` and `AssetRef` "as a basis for potential refactoring".
That refactoring happened (`specs/design/evaluate-path-consolidation/`), so the catalogue's subject
no longer exists. The analysis is preserved as
[`archive/2026-09-04-asset-lifecycle-duplication-audit.md`](../archive/2026-09-04-asset-lifecycle-duplication-audit.md).

The authoritative API detail is the module rustdoc of `liquers-core/src/assets.rs`; this document
gives the model that rustdoc assumes.

## 1. The public surface

An asset is **constructed and managed by an `AssetManager`**. There is no supported way to evaluate
an `AssetRef` directly: the evaluation body is private to the module, and the run entry points are
crate-internal. A caller obtains a handle from a manager, then reads from it.

| You want to… | Call |
|---|---|
| Evaluate a query | `EnvRef::evaluate` → `AssetManager::get_asset` |
| Evaluate a query with a payload | `EnvRef::evaluate_immediately` → `AssetManager::apply` |
| Fetch a keyed resource | `AssetManager::get` |
| Apply a recipe to a supplied state | `AssetManager::apply` |
| Start an ad-hoc recipe and follow it (a top-level caller, e.g. a web request with argument overrides) | `AssetManager::apply_queued` |
| Evaluate a nested query from inside a command | `Context::get_dependency_state`, or `Context::submit` then `Context::wait_for_dependency` (`Context::evaluate` = `submit` + drain) |
| Apply a query to a state from inside a command | `Context::apply` |
| Wait for a value | `AssetRef::get`; from inside a command, for a dependency, `Context::wait_for_dependency` |
| Look without waiting | `AssetRef::poll_state`, `AssetRef::status`, `AssetRef::try_poll_state` |
| Describe an asset to a client | `AssetRef::get_asset_info` |
| Install or remove a keyed value | `AssetManager::set_state`, `set_binary`, `remove`, `to_override` |

**Framework infrastructure**, not application API: `AssetData`, `AssetServiceMessage`, `JobQueue`,
`MetadataSaver`, `RunClaim` / `InlineRunClaim`, the run entry points, and direct access through
`AssetRef::data`.

## 2. The surviving methods, and how they relate

Four layers. Each has one job.

```
AssetManager::get_asset / get / apply        ← entry points: decide WHAT ASSET to build
        │
AssetRef::run / run_inline                   ← harnesses: decide HOW IT IS DRIVEN (spawn or not)
        │
AssetRef::evaluate(payload)                  ← the one body: decides NOTHING, does everything
        │
Environment::apply_recipe → interpreter::apply_plan → commands
```

| Method | Visibility | Purpose | Relationship |
|---|---|---|---|
| `AssetManager::get_asset(query)` | public | resolve a query through the maps, fast-track or schedule | delegates to `get` for a pure key |
| `AssetManager::get(key)` | public | resolve a keyed asset | builds a **keyed** asset |
| `AssetManager::apply(recipe, state, payload)` | public | ad-hoc evaluation against a supplied state | builds a **non-keyed** asset; always evaluates before returning |
| `AssetManager::apply_queued(recipe, state)` | public | ad-hoc evaluation that can be followed | builds the same **non-keyed** asset as `apply`, but returns without waiting: the default manager queues it; an inline manager evaluates it and returns it even when it failed. No payload; takes a job-queue slot, so never call it from inside an evaluation |
| `AssetManager::apply_immediately(…)` | **deprecated** | compatibility shim | forwards to `apply` |
| `AssetRef::run(payload)` | crate | spawning harness | `#[cfg(not(wasm32))]`; wraps `evaluate` |
| `AssetRef::run_inline(payload)` | crate | spawn-free harness | wraps `evaluate`; used by inline managers and on wasm |
| `AssetRef::evaluate(payload)` | **private** | the single evaluation body | reached by both harnesses, and by nothing else |
| `Environment::apply_recipe` | public hook | plan building and interpretation | the extension point for a custom environment |

The two harnesses differ **only** in how the service-message loop is driven: `tokio::spawn` plus
`tokio::select!` natively, `futures::join!` plus `futures::select!` inline. That is a platform
split, not duplication — collapsing it would mean giving up the spawned loop natively or faking a
spawn on wasm. `CORE-TOKIO-REMOVAL` owns changing it.

## 3. The execution flow, step by step

Every entry point reaches the same body, and the order inside it is invariant. Steps 5–7 are
load-bearing and must not be reordered.

| # | Step | Why it is here |
|---|---|---|
| 1 | Resolve volatility | the plan-time estimate, which registration and the context branch on. The run can still make the asset volatile (`Context::set_volatile`: the command's decision, a volatile dependency, or an ad-hoc asset's volatile plan); that is recorded on the asset before step 6 |
| 2 | Resolve the recipe | a key recipe either **hands off** to the key's registered owner, or is resolved through the recipe provider and adopted, so the asset evaluates its real recipe rather than a placeholder |
| 3 | Apply the recipe, with any payload installed on the context | `Environment::apply_recipe` → `interpreter::apply_plan`, which holds the authoritative payload gate |
| 4 | Record observed dependencies into metadata | **unconditional, for every entry point** — this is the asymmetry `CORE-EVALUATE-PATH-CONSOLIDATION` named |
| 5 | Install the value, its type identifier and type name | merged into the live metadata, never installed as a snapshot: the service loop is writing progress and log entries to the same record concurrently |
| 6 | Finalize status | the single status authority, reading the volatility recorded on the asset up to this point. It decides between four outcomes — `Volatile`, `Expired` (the evaluation consumed a stale dependency), `Ready`, `Error` — and must run **before** the notification and **before** persistence, so nothing observes or stores a non-final status. The manager is the authority on status; this ordering is what lets the store follow it |
| 7 | Send `ValueProduced` | after step 6, so a client that polls on the notification sees a terminal status |
| 8 | Persist | only if this is a **keyed** asset, this evaluation did not hand off, and its metadata does not say `stored: false` |
| 9 | Register in the dependency graph | self-limiting on status and ownership, so ad-hoc assets register nothing and a volatile asset is not a node at all. An asset that consumed a stale dependency has its version registered **directly**, because `DependencyManager::track_asset` refuses an `Expired` asset and that refusal would leave the graph asserting the key still holds its previous content. Only the key's registered owner registers — or, for a `cached: false` key with no registered owner, the unregistered asset built for it (`bound_owner_key`) — so a delegating asset registers nothing |

On failure the body propagates with `?` and the harness's failure routine is the single authority:
it clears the value, records the error in metadata, sets `Status::Error` and notifies.

## 4. Why the flows differ

There is one path. Evaluations still differ, along axes that are **properties of the asset**,
each decided when the asset is constructed — not branches in the evaluating code.

| Axis | Why it exists | What it changes |
|---|---|---|
| **Keyed or not** | whether the asset is associated with a key, and so whether anything can ask for it again | store target, map membership, reuse |
| **Initial state supplied** | the caller injects input that the identity does not describe, so the result is not reproducible from that identity | not keyed, so never stored and never reused |
| **Payload** | per-call caller context, deliberately *not* part of identity, and it cannot cross a key boundary | never mapped, never reused, never loadable |
| **Volatility** | the result is valid but single-use | stored, but with a status `try_fast_track` refuses |
| **`stored: false`** | the value should not take disk space | no store write of any kind; an existing stored copy is still read and preferred |
| **`cached: false`** | the value should not stay in memory | not registered in the key map, so each request builds a fresh asset; still the key's dependency-graph node |
| **Delegation** | another asset owns the key | hand-off: the owner writes, and no second dependency edge is recorded |
| **Fast-track** | a stored value is already valid | evaluation is skipped entirely |
| **Queued or inline** | manager policy (`AssetManager::eval_mode`) | scheduling and the status sequence only |

Delegation is a relationship between two assets, and **only the last is policy**; every other axis
is a property of the asset. `stored` and `cached` come from the key's recipe and are copied into the
asset's metadata at construction. Neither makes an asset volatile, alone or together.

This is why "one evaluation path" does not mean "every entry point is interchangeable". They are
thin *in evaluation logic*; construction still decides what an asset is, and construction is what
decides whether two concurrent callers converge on one asset. Two `apply` calls build two separate
ad-hoc assets and legitimately run the body twice; two `get_asset` calls for one query converge on
one mapped asset and run it once.

### Managed and unmanaged assets; argument overrides

Three terms used across the asset layer and its web API:

- A **managed** asset is held by its manager in the key map or the query map, so it can be found
  again by its address: a later `get_asset`, `get`, `lookup_query_asset` or `lookup_key_asset`
  returns it, and a second request joins it instead of building another.
- An **unmanaged** asset is in neither map. Only the holder of its `AssetRef` can see it. An asset
  is unmanaged when
  1. it was built ad hoc by `apply` or `apply_queued` (an initial state, a payload, or **argument
     overrides** from a web request);
  2. its plan is volatile (a volatile asset is used once and never mapped);
  3. a command in it declares `cached: false`;
  4. the query cache strategy does not retain it (`query_cache_strategy: none`, or a dependency
     whose creator keeps no intermediates).

  Whether a given asset is managed is answered, as the web API does, by asking the manager:
  `lookup_*_asset` for its address returns this very asset (same `AssetRef::id`), and it is not
  volatile.
- An **argument override** is a value, or a link, for a named argument of a query's **last
  action** given outside the query text: a recipe's `arguments` / `links`, or a web request's query
  string, JSON body or WebSocket `arguments` (`WEB_API_SPECIFICATION.md` §2.4). `Recipe::to_plan`
  applies them, resolving names against the command the query named (for an alias, the alias's own
  arguments — its head slots cannot be overridden) and converting a mismatched JSON type with a
  planning warning ([`RECIPES_AND_PLANS.md`](RECIPES_AND_PLANS.md#recipe-contract)).

**Recipes are the edge case.** A keyed recipe with `arguments` produces a *managed* keyed asset —
it is in the key map under the recipe's key — although its query-with-overrides has no query
identity of its own; the prefix before its last action is still a shared, cached query asset.

## 5. Keyed assets, storing, and persistence

**A keyed asset is an asset associated with a key.** Whether it is keyed, and which key, is known
when the manager creates it — the key is the argument the constructor was called with — and is
recorded on the asset. It is never re-derived from the recipe afterwards, because provider
resolution replaces that recipe mid-evaluation.

Three properties follow, in one direction only:

```text
stored     ⟹ keyed        only a keyed asset is written to the store
persistent ⟹ stored       only a stored asset can be loaded back
```

Read the contrapositive: **not keyed means never stored and never loadable.**

- A **volatile keyed** asset *is* keyed, so it is stored. It is not persistent: it is written with
  a status `try_fast_track` refuses, so the bytes exist for a person to inspect but the system will
  not reuse them.
- An **ad-hoc `apply`** asset is not keyed, so whether it may write never arises — even when its
  recipe is shaped like a key.
- A **query** asset is not keyed and is never stored.

### Persistence outcomes

| Case | Keyed | Written? |
|---|---|---|
| Keyed, non-volatile (recipe-defined) | yes | yes, loadable |
| Keyed, volatile | yes | yes, **not** loadable |
| Keyed, recipe says `stored: false` | yes | no — not even metadata; an existing stored copy is still loaded |
| Keyed, recipe says `cached: false` | yes | yes, loadable; the asset is simply not registered for reuse |
| Keyed, cancelled before its command returned (or by cascade, or a command's own `Error::cancelled`) | yes | no — neither value nor metadata; `Cancelled` with its cause is kept in memory only |
| Keyed, cancel requested after the command returned `Ok` | yes | yes, loadable — a completed run wins and the request is dropped |
| Keyed, replaced while running | yes | no — the late result is discarded and the replaced asset writes nothing more |
| Keyed, failed | yes | no — the error is kept in memory only |
| Keyed, delegating to the owner | yes | no — the owner writes |
| Query asset | no | no |
| `apply`, bare-key recipe | no | no |
| `apply`, recipe with a filename | no | no |
| `apply` with a payload | no | no |
| `set_state(key, state)` | yes | yes — an explicit install, which never evaluates; skipped when the **supplied** metadata says `stored: false` |

### Reusing a stored asset: what the fast track verifies

`try_fast_track` loads a stored entry instead of evaluating it. It admits only a stored status the
system would itself reuse — `Ready`, `Source`, `Override` — after reading a record with no status
and no version as a file with no metadata: `Source` without a recipe, `Ready` with one, with a
warning in the asset's log (§Content changed outside Liquers of [`ASSETS.md`](ASSETS.md)). Under `verify_versions: on_read` (the
default) it first re-hashes the bytes against the recorded version; a mismatch is an edit made
outside Liquers and is handled as in §Content changed outside Liquers of [`ASSETS.md`](ASSETS.md) —
adopted as input, or, under `external_change: corrupted`, deleted so the key is recomputed. The
decision is made under the asset's lock and applied after it is dropped. It then asks two
independent questions about every recorded dependency.

**A metadata-only entry is not a corrupted one.** A value with no byte form is stored as metadata
only, and every store answers such a key's `get` with `KeyNotFound` (`STORE_SEMANTICS.md` §2).
The fast track treats that answer as "no bytes": it skips deserialization, logs no corruption, and
falls through to evaluating the recipe. With no recipe the key answers exactly as an absent one, an
`Error` state with `AssetNotFound` (`liquers-core/tests/metadata_only_entry_reload.rs`).

**When nothing recomputes the key, the fast track's reason is the answer.** The fast track records
why it declined a stored value, and the evaluation reports it when the recipe provider has no
recipe for the key (`recipe_opt` is `None`; a provider error still propagates):

| Fast track declined because | Answer with no recipe |
|---|---|
| nothing is stored, or a metadata-only entry, or a stored status with no value (`Recipe`) | `AssetNotFound`, `key` set |
| a stored `Error` / `Cancelled` | the stored error, `key` set |
| any other status that is not reused (`Expired`, `Partial`, …) | `StatusConflict` |
| a degraded value (type not readable here) | `AssetNotSupported`, as `get_any_status` reports it |
| unreadable bytes | the deserializer's error, `key` set |
| an outside change treated as corrupted; a stale dependency | a `General` error saying so, `key` set |

With a recipe the recipe is evaluated as before.

**A store directory is a `Directory` state.** When `get` answers `KeyNotFound` and the store
reports the key as a directory, `-R/<dir>` finishes at once, with no job: status `Directory`, value
none, metadata naming the key with `is_dir`, which the next action receives
(`-R/data/-/ns-rec/file_records`). The asset is evicted on the next request, like `Volatile`, so the
directory is re-read every time, and nothing is stored for it. A recipe for a key the store holds as
a directory is not supported: the evaluation fails with `AssetNotSupported` and the recipe is not
run.

| Question | Answered from | Catches |
|---|---|---|
| Was this dependency recomputed into *different content*? | the dependency manager's version for the key; under `dependency_audit: on_load`, when the manager has none, the stored-records walk (`stored_dependency_state`) for a `-R/` or `-R-dir/` dependency recorded with a concrete version — the dependency's stored version **and**, recursively, what it recorded; a different version, a stale upstream or a missing one refuses | a dependency that ran again; under `on_load`, also one that changed before this process started, however far upstream |
| Is this dependency stale *right now*? | the dependency's live asset status, or failing that its stored metadata status | a dependency that expired and was never recomputed |

The second exists because the first is silent exactly where it matters most. A version comparison
needs a version to compare against, and a freshly started process's dependency manager holds none —
so across a restart the guard passes every recorded dependency vacuously. In-process the manager's
cascade hides that; across a process boundary nothing does.

**The manager is asked first, the store only as a fallback.** The manager is the authority on
status (see §Who decides status in [`ASSETS.md`](ASSETS.md)); the store is kept in agreement with
it, but it is the follower. A check that read the store first would agree with the manager in every
test that happens to have both, and disagree in production the moment they differ.

**Inconclusive is not expired.** A dependency the check cannot address — a command-implementation
node, or a key the store holds no metadata for — does not block the fast track. Refuse on positive
evidence of staleness, never on absence of evidence.

That asymmetry is deliberate and worth stating as a rule, because the two failure directions are
not equally visible. Failing *open* on a genuinely stale dependency serves wrong data: a test
catches it. Failing *closed* on an undeterminable one produces results that are still correct,
merely recomputed — every assertion in the suite still passes, and the loss arrives months later as
"everything got slow" rather than as a red test. **Where one direction of a mistake is invisible to
the test suite, the code must lean the other way, and a test must assert the lean.**
(`keyed_version_cascade::fast_track_proceeds_when_the_dependency_check_is_inconclusive`.)

### Routes into `Expired`

Every route but a supplied `Expired` status records an `ExpiryReason` on each asset it expires, through
`AssetManager::record_expiry` and in the same write as the status (details and log wording in
§Why an asset is `Expired` of [`ASSETS.md`](ASSETS.md)):

| Route | The asset itself | Its dependents |
|---|---|---|
| Queued manager's expiration monitor | `Direct { Deadline }` | `Cascaded { Deadline }` |
| Immediate manager's lazy check, on `get` / `get_asset` of a `Ready` asset whose deadline has passed | `Direct { Deadline }`, then a fresh asset is built | `Cascaded { Deadline }`, as from the monitor |
| `AssetRef::expire`, `AssetManager::expire(key)` | `Direct { Explicit }` | `Cascaded { Explicit }` |
| Evaluation that consumed a dependency expired meanwhile (step 6) | `Direct { StaleDependency }` | `Cascaded { StaleDependency }` |
| Cascade from a new version (`Updated`), an audit (`Audit`), an outside edit (`UpdatedInStore`) or a removal (`Removed`) | not expired | `Cascaded { … }`; a **running** keyed dependent that read the changed key is superseded on `Updated` / `UpdatedInStore` (unmapped, then cancelled or detached, [`ASSETS.md`](ASSETS.md) §A run that goes stale) and takes the stale-dependency route on the others |
| `set_state` / `set_binary` with a supplied `Expired` status | no reason recorded (kept as supplied); the log gains the warning `Asset expired` and an after-the-fact info entry | `Cascaded { Updated }` for the written version |

**Lazy expiry cascades.** The immediate manager has no monitor: laziness is how it discovers that
a deadline has passed, and once it knows, the consequences follow — it expires the asset through
the same cascading primitive the monitor uses. A dependent inherits its dependencies' earliest
deadline, so a dependent read before its root reaches its own deadline and is recomputed too. A
dependent that carries no such deadline (its stored copy was written without one, say) is served
from its last value until the root is looked up; `trigger_dependency_audit` or
`DependencyAuditPolicy::OnLoad` catch it.

The immediate manager's lazy check compares the **deadline**, not the status. It used to test the
status, which is never `Expired` at that point, so it never fired
(`IMMEDIATE-MANAGER-LAZY-DEADLINE-EXPIRY-NEVER-FIRES`, fixed).

### Ownership versus registration

Ownership is approximated by keyedness. Whether the manager **registers** a keyed asset in its key
map is a separate caching-and-sharing decision belonging to the manager: declining to register a
non-volatile keyed asset still produces correct results, and a volatile keyed asset is deliberately
never registered. At most one asset is registered per key.

A non-volatile keyed asset that writes while not the registered owner records a **warning in its
metadata** rather than failing. The gray zone is legal; it is simply no longer silent. The exact
contract — whether registration can be guaranteed, how to observe it without a lock, and what a
protected registration does when the asset expires — is
[`issues/ASSET-REGISTRATION-OWNERSHIP-CONTRACT`](../issues/ASSET-REGISTRATION-OWNERSHIP-CONTRACT.md).

## 6. What reaches metadata

Facts recorded during evaluation, and where a client reads them:

| Fact | `MetadataRecord` | `AssetInfo` |
|---|---|---|
| The key, when the asset is keyed | `key` | `key` |
| Payload requirement of the plan | `payload_required` | `payload_required` |
| Volatility | `is_volatile` | `is_volatile` |
| Store and reuse opt-outs, from the recipe | `stored`, `cached` | `stored`, `cached` |
| Observed dependencies | `dependencies` | — |
| Status, type identifier, type name | yes | yes |

The payload requirement is the plan's, not the caller's: a plan needing no payload records `None`
even when one was supplied. A keyed asset and a non-keyed query asset built from the same query are
therefore distinguishable in metadata, which they were not before.

It is recorded *before* the gate that rejects a missing payload, so the rejected asset carries it
too. That is the case where it matters most: a client reading `AssetInfo` to decide whether to
prompt for a payload sees the error and the reason together, rather than an error beside
`payload_required: None`.

## 7. Execute-once

An asset's body runs once, on both paths.

- Queued: `RunClaim`, an atomic status transition with a `Drop` repair that re-submits to the queue.
- Inline: `InlineRunClaim`, the same transition, with a `Drop` repair that restores a re-runnable
  status instead — there is no queue to re-submit to.

`Status::Dependencies` is an **active** state in both: its runner is merely parked awaiting a
child, so claiming it would let a second caller re-run a live evaluation. Both repairs therefore
cover `Dependencies` as well as `Processing`: a status only a live runner can hold, left behind by
a runner that is gone, is not merely un-run but — since the claim reads it as active —
permanently unclaimable.

The inline repair makes the asset claimable again, and a caller already parked on it takes the run
over. A caller that loses the claim subscribes to the asset's notifications *before* it tries to
claim, and on every notification it tries to claim again: after the repair (`StatusChanged(Recipe)`)
one parked caller wins and runs the asset with its own evaluation, and the others go on waiting
for it. A parked caller stops waiting without running when the asset finishes (`JobFinished`, or a
finished status) or is removed (`Removed`). Intermediate notifications — `Dependencies`,
`Processing`, progress — do not start a second run, because the claim refuses an active status.

`Drop` cannot await the asset's lock, so the inline repair is applied only when the lock is free.
When another task holds it, the dropped claim instead marks the asset's run as abandoned and wakes
every receiver without changing the latest notification. The next inline claim — a parked caller
retrying, or a caller arriving later — finds the mark on the `Processing` / `Dependencies` status,
clears it, logs a warning and takes the run over. Every successful claim clears the mark, and only
a dropped armed claim sets it, so a live run is never taken over.

A caller that does not win the claim **waits** for the running evaluation. Refusing it is wrong and
was tried and reverted once: a genuinely async command yields, so a second legitimate request
arrives mid-evaluation and must join the first rather than be turned away.

## 8. Cross-reference

| Topic | Document |
|---|---|
| Asset model, statuses, state machine | [`ASSETS.md`](ASSETS.md) |
| API-level contract | [`api/DOC_03_ASSETS_EXECUTION_LIFECYCLE.md`](api/DOC_03_ASSETS_EXECUTION_LIFECYCLE.md) |
| `Status::Dependencies` semantics | [`DEPENDENCIES_STATUS.md`](DEPENDENCIES_STATUS.md) |
| Payloads | [`PAYLOAD_GUIDE.md`](PAYLOAD_GUIDE.md) |
| Recipes and plans | [`RECIPES_AND_PLANS.md`](RECIPES_AND_PLANS.md) |
| Why it is built this way | [`../design/evaluate-path-consolidation/`](../design/evaluate-path-consolidation/) |
| The duplication this removed | [`../archive/2026-09-04-asset-lifecycle-duplication-audit.md`](../archive/2026-09-04-asset-lifecycle-duplication-audit.md) |

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-22 | §Routes into `Expired`: a running keyed dependent is superseded by a content change, or takes the stale route, instead of the cascade being dropped. | phase-5, `design/cancel-superseded-evaluations/` |
| 2026-10-27 | §7: a dropped inline claim that cannot take the lock marks the run abandoned and wakes waiters; the next inline claim takes it over. | `design/inline-run-claim-repair-under-lock-contention/` |
| 2026-10-25 | §Reusing a stored asset: with no recipe, the fast track's reason for declining is the answer (`AssetNotFound` for an absent or metadata-only key); a store directory is a `Directory` state, never cached; a recipe for a directory key fails with `AssetNotSupported`. | `design/key-without-recipe-answer/` |
| 2026-10-20 | Links to `reference/api/DOC_08_RECIPES_PLANS.md` follow its promotion to `reference/RECIPES_AND_PLANS.md`. | DOC-08 promotion |
| 2026-10-20 | §Reusing a stored asset: a stored record with no status and no version is first read as `Source` (no recipe) or `Ready` (recipe), with a warning; a dependency with status `None` is inconclusive. | phase-5 (`design/js-store-page-metadata-status/`) |
| 2026-10-20 | §7: a caller parked on an inline run takes the run over when the runner's future is dropped; `INLINE-DROP-REPAIR-STRANDS-EXISTING-WAITERS` is fixed. | `design/inline-waiter-recovers-dropped-run/` |
| 2026-10-17 | Steps 1 and 6: volatility can be recorded during the run and is read at finalization. | `design/runtime-volatility` |
| 2026-10-12 | §1–2 `AssetManager::apply_queued`; §4 the terms managed / unmanaged asset (four causes, how to tell) and argument override, and the keyed-recipe edge case. | phase-5, `design/axum-query-named-arguments/` |
| 2026-10-09 | §Persistence outcomes: the cancelled, cancelled-after-completion, replaced-while-running and failed rows. | phase-5 (`design/asset-cancellation-outcome/`) |
| 2026-10-08 | §Reusing a stored asset: a metadata-only entry is recomputed from its recipe without a corruption report, and answers like an absent key when there is none. | phase-5 (`design/metadata-only-entry-reload/`) |
| 2026-10-08 | §Reusing a stored asset: under `on_load` the version question is answered by the stored-records walk, recursively (records are direct since `design/dependency-chain-analysis-cost/`). `AuditPolicy::OnLoad` corrected to `DependencyAuditPolicy::OnLoad`. | phase-5 (`design/dependency-chain-analysis-cost/`) |
| 2026-10-07 | §Persistence outcomes: a keyed asset cancelled before its write is not written and records persistence status `None`. §Routes into `Expired`: a supplied `Expired` status records no reason and logs `Asset expired` plus an after-the-fact info entry. Lazy deadline expiry on the immediate manager cascades; new paragraph "Lazy expiry cascades" with the dependent-read-first case. | phase-5 (`design/save-to-store-skip-outcome/`, `design/supplied-expired-status-reason/`, `design/immediate-lazy-expiry-cascade/`) |
| 2026-10-02 | Reviewed against `design/dependency-audit-and-expiry-provenance/`. §1: `Context::submit` / `wait_for_dependency`. §Reusing a stored asset: the content check under `verify_versions: on_read` comes first, and the version question resolves the store under `dependency_audit: on_load`. New §Routes into `Expired` naming the reason each route records, with the corrected immediate-manager lazy deadline check. | phase-5 |
| 2026-09-27 | Reviewed against `design/record-streams/` Phase 5. Steps 8 and 9, §4's axes, §5's persistence table and §6's metadata table now cover the `stored` and `cached` recipe flags: `stored: false` skips every write but still reads an existing copy, `cached: false` skips registration but keeps the asset the key's graph node, and neither is volatility. Details in `ASSETS.md` §`stored` and `cached`. | phase-5 |
| 2026-09-15 | Step 6 now names the four outcomes the status authority decides between, including the stale-dependency one, and step 9 records the dependency-graph branch. Added §Reusing a stored asset: what the fast track verifies — the two dependency questions, manager-before-store, and "inconclusive is not expired" with the reason that rule has to be stated. | `stale-dependency-status-finalization` |
| 2026-09-04 | Recorded two corrections from the PR #61 review: the payload requirement is written before the gate that rejects a missing payload, and both `Drop` repairs cover `Dependencies` alongside `Processing`. Added the inline repair's residual limit (`INLINE-DROP-REPAIR-STRANDS-EXISTING-WAITERS`). | PR #61 review |
| 2026-09-04 | Rewritten. The document's former purpose — cataloguing duplication between the evaluation paths as a basis for refactoring — was completed by `evaluate-path-consolidation`, leaving most of its body false at HEAD. Now describes the public surface, the surviving methods and their relationships, the step-by-step flow, and the axes along which evaluations differ. Paths A–D, the asymmetry table and the issue list are archived. | `design/evaluate-path-consolidation/` phase 5 |
| 2026-08-26 | Previous revision, as the "Comprehensive Map". | — |
