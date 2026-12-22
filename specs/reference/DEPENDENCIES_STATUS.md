---
title: Status::Dependencies Specification
kind: reference
audience: internal
area: [core/assets]
reviewed: 2026-12-22
---
# Dependencies Status Specification

## Overview

`Status::Dependencies` is the lifecycle state used when an asset cannot expose a value because it
is waiting for one or more dependency assets. It is not a terminal state and it does not contain
asset data: `poll_state()` returns `None` while the asset is in `Dependencies`.

The dependency graph remains the source of truth. Static plan dependencies, runtime dependencies
recorded by `Context`, persisted `MetadataRecord.dependencies`, and `DependencyManager` edges are
the dependency facts. `Status::Dependencies` only describes the current lifecycle wait.

## Issue F-1 and the implemented fix

Review issue **F-1** identified a hard deadlock in pure-key recipe delegation:

1. Parent asset `A` starts in the job queue and occupies one queue slot.
2. During `AssetRef::evaluate_recipe()`, `A` discovers that its recipe delegates to keyed asset
   `B`.
3. The old code called `B.get().await` directly while `A` still occupied its slot.
4. If the queue was already at capacity, `B` stayed `Submitted` and could not start. A delegation
   chain deeper than queue capacity therefore hung forever.

The current implementation solves F-1 by routing delegation through the ordinary dependency-wait
machinery:

- `AssetRef::record_dependency_on_asset(&child)` is called before waiting, but **records nothing in
  the delegation case**. See "Delegation is a hand-off, not a dependency" below.
- `AssetRef::enter_dependencies(&child)` moves the parent to `Status::Dependencies` and notifies
  observers that the parent is blocked on the child.
- If the delegated child is still only queued, the parent path runs that child job itself (on the
  queued manager in a task of its own, which the parent awaits). This is the current deadlock guard: the child no longer needs to wait for another queue slot before it can
  make progress.
- When the delegated child fails, `wait_for_dependency` returns its error and the parent's run
  records it (`Error`, or `Cancelled` for a cancelled child); the wait does not set the parent's
  status itself.
- `AssetRef::leave_dependencies_for_resubmit()` clears the dependency wait once the child is ready,
  and the parent can finish normally.
- `JobQueue` is notify-driven (`Notify`) rather than a periodic sleeper, so submitted work and job
  completion wake dispatch promptly. `DefaultAssetManager::with_capacity()` allows capacity=1
  regression coverage, and `shutdown()` stops queue/expiration background tasks.

The result is that the parent no longer waits invisibly in `Processing`; consumers see
`Dependencies`, and a queued child can progress even under queue-capacity pressure.

## Delegation is a hand-off, not a dependency

**Two assets that resolve to the same key are one node of the dependency graph.** `DependencyKey`
is the node identity, so a wait between two such assets has no edge to record.

This is exactly the delegation case. `AssetRef::evaluate_recipe` asks
`AssetManager::owned_key_asset(&key)` — with the key taken from *its own* recipe — whether some
other asset is the registered owner. When one is, the delegate is by construction registered under
the caller's own key, so both ends of any edge would be that same key.

`AssetRef::record_dependency_on_asset` therefore tests node identity before it writes anything and
returns `Ok(())` on a match: no `DependencyRecord` in parent metadata, and no edge offered to
`DependencyManager`. Both omissions matter.

**Identity comes from `AssetRef::bound_key_candidate()`** — the key each asset was *constructed*
with — and only falls back to the recipe-derived `DependencyKey`. `AssetData::recipe` is mutable:
provider resolution replaces it mid-evaluation, which is the same reason
`Context::schedule_dependency_asset` classifies a keyed dependent by `owner_key()` rather than by
its recipe. An owner whose recipe resolved to a pure-key alias `L` would otherwise look like a
different node than the delegate still holding `K`, and the edge `K -> L` would be recorded
carrying the *owner's* version — a version for `K` — which `DependencyManager::add_dependency`
compares against `L`'s and can expire `K` for.

- A self-record in metadata is persisted, and `DependencyManager::track_asset` feeds persisted
  records back through `load_from_records`, so it would reinstall a self-edge on every reload.
- `DependencyManager::would_create_cycle` returns `true` whenever `dependent == dependency`. That
  is the correct answer to the question it is asked; the fix is to stop asking it. Until 2026-08-12
  the delegation branch did ask, and so returned `Error::dependency_cycle` unconditionally — it
  could never succeed (`ASSET-KEYED-DELEGATION-ALWAYS-CYCLES`,
  `specs/design/keyed-delegation-hand-off/`).

The wait itself is unchanged: `AssetManager::wait_for_dependency` still provides the F-1 progress
guarantee. `DependencyManager::track_asset` needs no special case, because it resolves a key
through `AssetRef::bound_owner_key()`, which returns `None` for a non-owner — a delegating asset
does not re-register a version for the key or expire the owner's dependents.

Genuine dependencies between *different* keys are recorded exactly as before, and **genuine
self-dependency is still rejected**. The exemption is narrow in two ways: it applies only when the
two assets are the same node, and it lives only in `record_dependency_on_asset`, whose sole
production caller is the delegation branch. A runtime self-dependency — a command calling
`Context::evaluate` on its own asset's key — travels a different path entirely
(`schedule_dependency_asset` → `register_scheduled_dependency` → `would_create_cycle`) and still
fails fast with `Error::dependency_cycle`. That is pinned by
`liquers-core/tests/dependency_scheduling.rs::test_keyed_asset_evaluating_its_own_key_is_a_cycle`.

## Current contract

- `Status::Dependencies` is the only status used for dependency waiting; there is no
  `WaitingForDependency` status.
- `Status::Dependencies` has no data, is not finished, is not considered processing, and remains
  cancellable like `Processing`.
- Dependency edges are graph/metadata facts, not status facts. Scheduler-local wait bookkeeping is
  diagnostic only.
- **Every non-volatile keyed asset carries a concrete version.** It is assigned on the evaluation
  path — `Version::from_content` of the serialized value (a content hash, flagged by bit 127; see
  §Content changed outside Liquers in [`ASSETS.md`](ASSETS.md)), or `Version::new_unique()` when
  the value does not serialize — in the same write transaction as the status change, so no observer can read
  an asset that is ready but unversioned. A **non-keyed (query) asset gets none**: it is not a
  graph node, and serializing one would cost the commonest path in the system for a version
  nothing reads. A **volatile** asset gets none either.
- `Version::unknown()` (`Version(0)`) means the version is not known — and **only** that. It is not
  a marker for "this asset does not participate in invalidation". Unknown versions may record
  edges, but they must not replace an already-known dependency version in metadata.
- **A version is a fact about metadata, never about the value.** `AssetManager::version(key)` reads
  a live asset's metadata, else the store's sidecar, and never the value itself — so a key whose
  data has been deleted but whose sidecar remains still answers. That is deliberate: it is what
  lets a user delete large intermediates and keep the results derived from them.
- **`add_dependency` records; it does not verify.** This changed: it used to compare the recorded
  version against the manager's and expire the dependent on a mismatch. Recording is in-memory and
  happens on every edge; verifying may need a store read and is meaningful only on load or on
  demand, so fusing them put verification on the hot path and left nowhere to express a policy.
  The dependency graph now performs **no I/O**.
- **Verification is opt-in.** `AssetManager::trigger_dependency_audit(query)` and
  `trigger_dependency_audit_all_registered()` ask the graph which versions it is missing. The
  per-key audit asks over the key's **upstream closure** in the graph (`missing_versions_for`), not
  only its direct edges. It trusts versions the manager knows and walks through them. Each
  store-resolvable gap (`-R/`, `-R-dir/`) is first resolved through the stored-records walk
  (`AssetManager::stored_dependency_state`, §Consistency policies). A gap that is stale upstream
  expires its dependents with `StaleDependency`. Any other gap's current version comes from
  `AssetManager::dependency_version`, which never evaluates, and is handed to
  `DependencyManager::audit_version`. `trigger_dependency_audit_store(root, mode)` audits the
  stored values themselves, typically on start. Nothing in `liquers-core` calls any of them; the
  `_with(…, AuditMode)` variants take a mode.
- **An audit compares current with recorded versions, also on first observation.**
  `register_version` treats a first registration as "no change" for every edge except one
  recording a concrete, other version (next bullet but four), which is right on the evaluation
  path and too little for an audit: after a restart the version map is empty, so the first
  thing an audit learns is the current version. `audit_version` records the version and expires
  every dependent whose edge does not record exactly that version — an edge recording
  `Version::unknown()` included, as for any change. A current version of 0 ("none") follows
  `report_no_version`'s rules instead: only edges that expected a concrete version are expired.
  The root is not expired; its dependents get `Cascaded { Audit { found }, … }`.
- **`AuditMode::ReportOnly` changes nothing.** It goes through `stale_edges`, registers no
  version, removes no edge and expires nothing; the `AuditReport` lists what was `checked` and the
  direct `findings` (`AuditFinding { dependency, dependent, expected, found }`) that `Expire` mode
  would have expired. In `Expire` mode `expired` also lists the transitive keys.
  `AuditReport` and `AuditFinding` are `#[non_exhaustive]`, with `AuditFinding::new` for
  managers outside core.
- **`DependencyAuditPolicy` decides when stored dependents are checked.** It is set per
  environment (`AssetManagerOptions::with_dependency_audit`, or `assets.dependency_audit` in
  [`ENVIRONMENT_CONFIG.md`](ENVIRONMENT_CONFIG.md)) and read through
  `AssetManager::dependency_audit_policy()`:
  - `Explicit` (default): only the audits above.
  - `OnLoad`: also when `try_fast_track` loads a stored keyed asset. For each recorded dependency
    the version map does not know, and only for a store-resolvable key with a concrete recorded
    version, the dependency manager resolves it with the stored-records walk
    (`stored_dependency_state`). The walk checks the dependency's stored version **and**,
    recursively, everything that dependency recorded. A different stored version, a stale upstream,
    or no durable version refuses the stored copy, so it is recomputed. A recorded unknown is
    compatible and not asked. A stored version is compared by equality, not `Version::matches`,
    which would accept a current 0. What the walk confirms is registered, so it is read once per
    process. The two policies are compared in §Consistency policies.
- **A write through Liquers is always a change.** `set_binary`, `set_state` and
  `AssetManager::publish_version` register the written version with `register_written_version`,
  not `register_version`. When the map holds no version for the key, as after a restart while
  dependents served from the store carry edges recording the old one, the write still expires
  every dependent whose edge does not record exactly the written version. Rewriting the version
  the map already holds expires nothing.
- **A folder listing is a versioned dependency.** `-R-dir/<dir>` (`GetAssetDirectory`) — for the
  store root `-R-dir`, the encoding of that query, so a listing recorded from a query and one built
  from a key are the same node (likewise `-R` for the root key); a stored record spelled `-R-dir/`
  or `-R/` is mapped to that spelling when `load_from_records` loads it — has, as its version, the content hash of its sorted, length-prefixed names (`listing_version`) — membership
  only, so rewriting an existing member does not change it (the member's own key cascades). The
  step builds its value and its version from the same `listdir` read. After registering the
  version it reads the listing again (up to three reads in all): a write that landed before the
  registration skipped its refresh, so a moved listing is registered and used instead. It records
  the edge and registers the version, and also sets the listing version on its own
  query asset's metadata: `-R-dir/` is an evaluation boundary, so the dependent learns the version
  from there through `wait_for_dependency_recording` and `track_asset` / `load_from_records`.
  After every manager-mediated write or removal — an evaluation persisting a keyed value,
  `set_binary`, `set_state`, `remove`, `makedir`, `removedir`, and an outside change deleted as
  corrupted — the parent
  listing is recomputed by `refresh_listing_version`, **only if** the version map already holds a
  version for it, and its dependents are expired with `Updated { version }` when it moved. The
  refresh then climbs towards the root, because a write that creates a folder adds it to the
  listing above, and a removal that empties one may drop it there: it climbs past a registered
  listing only when its old or new version is the empty listing's (or the old one is unknown),
  and past an unregistered one only when some higher listing is registered. An ordinary write into
  an existing, non-empty folder still reads one listing, and a write under no registered listing
  reads none. A `listdir` error there is logged, not fatal, and ends the climb. A change made to the folder outside Liquers is
  found only by an audit. A write after the step's last read, but before the dependent records its
  edge, is caught when the edge is recorded (next bullet).
- **A cascade that reaches a running dependent is not dropped.** A keyed dependent in
  `Dependencies`, `Processing` or `Partial` that the run has **read** the changed key for
  (`AssetData::consumed`) is superseded on new content (`Updated`, `UpdatedInStore`, or a new
  version of its own recipe, which `register_recipe_version` checks directly because the run's
  recipe edge is registered only at completion): it is unmapped and cancelled or detached by the
  stale-run policy ([`ASSETS.md`](ASSETS.md) §A run that goes stale). On any other cause, and for a
  running query asset, it takes the stale-dependency route and finishes `Expired`. A key the run
  has not read yet (an edge left by an earlier run, a planned input) changes nothing.
- **An edge recorded against a superseded version marks the dependent stale.** When an evaluating
  asset records its edge to a dependency (`AssetRef::record_dependency_on_asset`), it compares the
  version the dependency's value carries with the version the map currently holds. If both are
  concrete and differ, the dependency changed after the dependent read it and before the edge
  existed, so that change's cascade could not reach it. The dependent is not expired from under
  itself while running: it takes the stale-dependency route (`note_expired_dependency`, as for a
  dependency that expired mid-evaluation) and finishes `Expired` with
  `Direct { StaleDependency }`, to be recomputed on next access. `add_dependency` itself stays a
  pure recorder. An unknown version on either side is no evidence and marks nothing.

  A dependency a command **records** (`Context::add_dependency`) instead of waiting for has no
  edge until the run completes, so the same check runs at completion
  (`AssetRef::complete_evaluation`): a record whose concrete version differs from the concrete
  version the map holds takes the same stale route, for keyed and query assets alike. A write that
  lands after that check but before `track_asset` registers the edges is caught right after it
  (`expire_if_superseded`): the asset is expired with `Direct { StaleDependency }`, and a keyed
  owner's dependents cascade with the same cause. A keyed asset is expired under
  `key_mutation_lock` and only while no other asset is registered for its key, so an asset a
  concurrent `set_state` replaced does not write its expired metadata over the replacement's.
- **A change expires only what it provably affects.** Each edge records the version its dependent
  observed, and `register_version` spares a dependent only when that expectation is concrete and
  equal to the new version. A **first** registration is not a change, except for an edge
  recording a concrete, *other* version: only a stored dependency record produces one (a plan
  registers an edge to a key it has no version for as `Version::unknown()`), so its dependent,
  loaded from the store, was built from content this process has just replaced. That dependent is
  expired; an edge recording `Version::unknown()` is spared, as the evaluation path requires. This
  is what lets the trusting policy's cascade reach values loaded after a restart. An edge recording `Version::unknown()` is expired: no evidence either
  way is not evidence of safety, and `propagate_attribution` records every attribution edge that
  way, so sparing them would drop every keyed dependent reached through a non-keyed expression out
  of the cascade. The invariant, which is stronger than the case list: **this expires a subset of
  what an unconditional cascade expires, and drops a dependent from that set only on positive
  evidence.**
- **The edge's expected version is caller-trusted.** Nothing validates that it was ever true; it is
  whatever the caller observed. That is only sound because a concrete version reaches
  `add_dependency` solely for a dependency that had one — a volatile, non-keyed or not-yet-versioned
  dependency yields `Version::unknown()`. A change that made any caller synthesize a concrete
  version would reintroduce spurious expiry.
- Dependency-cycle checks use `DependencyManager::would_create_cycle()` / `add_dependency()` and
  static dependency discovery. There is no separate canonical wait-cycle graph.
- **A `cached: false` keyed asset is still its key's graph node.** Such an asset is never
  registered in the manager's key map, so registration cannot identify it as the key's owner.
  `AssetRef::bound_owner_key` — which `track_asset` and the stale-dependency path both use to
  decide whether an asset is a keyed node — therefore also answers the key for an **unregistered**
  asset that was constructed for the key, is not volatile, and whose recipe targets the key and
  declares `cached: false`, provided **no other asset is registered** for it. Its dependencies are
  recorded and its version registered like an owner's, so a change upstream still reaches its
  dependents. A registered owner, when there is one, stays the only answer, which keeps a
  delegating asset answering `None`.
- **Expiring a key no registered asset holds expires its stored copy.** `expire_dependencies_result`
  expires each expired key through its registered asset when there is one; otherwise — the normal
  case for a `cached: false` key — it rewrites the store's metadata for the key to `Expired`, only
  when a copy exists and its stored status is `Ready` or `Override`. Without that, the stored copy
  would stay `Ready` and a fresh process would fast-track data the graph knows is stale. An
  evaluation already in flight writes after that expiry, so the write is followed by a re-check:
  a recorded input whose concrete version differs from the concrete version the map holds rewrites
  the just-written copy as `Expired` with `Direct { StaleDependency }`
  (`AssetRef::expire_written_copy_if_inputs_superseded`) — under `key_mutation_lock`, and only
  while the stored copy still carries the version and dependency records this run wrote.

## What a dependency record holds

A keyed value's `MetadataRecord.dependencies`, and the graph edges registered for it, hold its
**direct** dependencies only: what its own plan reads. Transitive structure is the dependency
manager's: the cascade follows the direct edges, and the stored-records walk follows the direct
records (§Consistency policies). Before 2026-10-08 a record also listed everything upstream. That
cost O(n²) records and O(n⁴) analysis over a chain of n links
(`EVALUATING-A-LONG-DEPENDENCY-CHAIN-GETS-SUPER-LINEARLY-SLOW`), and lost which dependency was
direct.

"Direct" means the **nearest addressable** dependency:

| A plan step | Records |
|---|---|
| `GetAsset*` of key `K` | `-R/K` and, when a recipe serves `K`, `-R-recipe/K`. Nothing `K`'s recipe reads |
| `GetAssetDirectory` of `D` | `-R-dir/D` |
| `GetAssetRecipe` of `K` | `-R-recipe/K` |
| a keyed asset `K`'s own evaluation | `-R-recipe/K`: its own recipe |
| an action | its command's metadata and implementation keys, and each link parameter's query |
| `Evaluate(query)`, nested `Step::Plan` | what *their* steps record (no key of their own; `Evaluate` children relabelled `StateArgument`), and the records its run added |
| a command, at run time | what it records: `Context::get_dependency_state` / `submit` record the query, `Context::record_listing` records `-R-dir/D`, `Context::add_dependency` anything |

**Recipe keys are versioned.** The version of `-R-recipe/K` is a content hash of `K`'s recipe
(`recipes::recipe_version`): the recipe serialized to JSON with object keys sorted, every declared
field counted (`title` and `description` included) except the provider-derived
`has_circular_dependencies` / `circular_dependency_key`. No recipe hashes JSON `null`, so a removed
recipe is a change too. It is registered (`assets::register_recipe_version`, which cascades with
`Updated`) where a recipe is resolved: by the owner of `K` when it evaluates, by the plan walk for a
read served by a recipe (and a `GetAssetRecipe`, found or not), and after a write the asset manager
mediates into a folder, which re-resolves every recipe key the map holds under that folder
(`refresh_listing_version`, first level). So editing `recipes.yaml` through Liquers expires the keys
whose recipe changed and what read them, rooted at `-R-recipe/K`; a recipe edited outside Liquers is
caught by the next `on_load` check or audit, where `-R-recipe/` keys are store-resolvable
(`DependencyKey::is_store_resolvable`) and resolve to the provider's current recipe
(`design/recipe-dependency-versions/`).

**Run-time records cross non-keyed boundaries.** When `Context::wait_for_dependency_recording`
receives the state of a **non-keyed** dependency (a cut predecessor's `Evaluate`, a link, a query a
command evaluates), it merges that state's records into the dependent's, so a cut plan records what
the expanded plan records, and expires when any of it changes. A keyed dependency is a node, and is
not inherited: recording stops at the nearest addressable dependency, as above. Records merge
through a key index, linear in the number of records (`design/search-read-dependencies/`).

Stored values written before 2026-10-08 keep their transitive records. They are read as they are:
extra edges only make invalidation more eager, and they disappear at the next recomputation.

**Analysis summary versus record.** The plan analysis (`analyze_plan_dependencies`) still walks
the whole reachable recipe graph, because three things are transitive:
- **volatility:** a recipe built on a recipe that declares `volatile: true` is volatile;
- **expiry:** expiries combine along the chain;
- **cycles:** a cycle anywhere upstream is an error.

The walk produces two separate results: the direct list, recorded, and a per-key
`DependencySummary` (declared volatility, combined expiry), applied to the plan and never
recorded. Each reachable recipe is analysed once per analysis, keyed by key and caller CWD. An
on-path set makes the cycle check O(1), so the walk is linear in the reachable recipe graph. It is
iterative, with an explicit stack, so a chain's length does not bound it. A link parameter
contributes its expiry and its own recipe's `volatile` flag only. A `GetAssetRecipe` contributes
expiry only.

**What a fast-track load contributes.** Whatever the policy, a stored value loaded with a
consistent version registers that version and all its recorded edges in the dependency manager
(`try_fast_track` → `load_from_records`; an edge to a dependency with no version yet is kept). So
the manager always holds every edge it has seen, without any extra read.

## Consistency policies

While an asset manager runs, the asset and dependency managers are the source of truth for what
the store holds, and nothing is meant to change the store behind their back. Between runs anything
may have changed: a command upgraded (its implementation version), a file edited, a value
recomputed elsewhere. What differs between the policies is **how much a restarted process checks
before serving a stored value**, that is, how much inconsistency it tolerates. Set it with
`DependencyAuditPolicy` (`AssetManagerOptions::with_dependency_audit`, or `assets.dependency_audit`
in [`ENVIRONMENT_CONFIG.md`](ENVIRONMENT_CONFIG.md)).

| | **`Explicit`** (default, trusting) | **`OnLoad`** (conservative) |
|---|---|---|
| Loading a stored value | Each recorded dependency is compared with what the dependency manager **already knows**: command versions (always known), and values already loaded or computed in this process. A dependency it does not know is **trusted**. | A recorded dependency the manager does not know is **resolved from the store** by the stored-records walk: its stored version and, recursively, what it recorded. A mismatch, a stale upstream or a missing intermediate refuses the load, and the value is recomputed. |
| Status check | A recorded dependency whose *stored status* does not permit reuse (`Expired`, `Error`, …) refuses the load: one level deep. | The same, and the walk applies it recursively. |
| Cost | No extra reads. | One metadata read per unknown upstream value, once per process (confirmed values are registered). |
| Inconsistency tolerated | A value built on an upstream that changed between runs can be served until something touches that upstream (its recomputation cascades through the edges loading registered) or an audit runs. | None that the stored records can show. |
| Audits | When the application calls them: per key (`trigger_dependency_audit`, over the manager's upstream closure), everything registered (`trigger_dependency_audit_all_registered`), or **the whole store**, typically once on start (`trigger_dependency_audit_store`). | Available, rarely needed. |

**Common to both.** Stored bytes are checked against their own recorded version when read
(`verify_versions`), which catches corruption and edits between runs. Whatever is loaded registers
its edges. A change made *while* the manager runs, behind its back, is out of scope for both. A
`sync`/reload operation is a separate feature: `ASSET-MANAGER-CANNOT-BE-SYNCHRONIZED-WITH-THE-STORE`.

**The stored-records walk** (`AssetManager::stored_dependency_state(dep_key)`). It never evaluates
and reads metadata only.
- **Answers.** A version the manager holds is authoritative (`Known`). Otherwise the key's stored
  metadata is read and its records are checked recursively, which gives one of:
  - `Confirmed(version)`: the version and the edges are registered;
  - `Stale { version, dependency }`: names what broke, and registers nothing;
  - `Unresolvable`: absent, unversioned, unreadable, or a key no store answers.
- **Comparison rules.**
  - Against a known version, `Version::matches`.
  - Against a stored version, equality.
  - A recorded `Version::unknown()` is compatible and not followed.
  - An `Unresolvable` store-resolvable dependency breaks the record: a missing intermediate is a
    stale upstream.
  - A stored `Status::Recipe` (a value removed with its version kept) vouches for its dependents,
    as on the fast track.
- **Shape.** It is iterative. One audit shares a memo, so each stored value is read once.
  `AuditMode::ReportOnly` registers nothing.

**The startup audit.** `trigger_dependency_audit_store(root, mode)`:
- **What it checks:** every stored `Ready` or `Override` value under `root` that has dependency
  records, each through the walk.
- **In `Expire` mode:** a stale one is persisted `Expired` with
  `Direct { StaleDependency { dependency } }`, and its registered dependents are cascaded.
- **What it registers:** a confirmed one, so the managers start out knowing it.

It is optional: the application calls it, usually right after building the environment (the
`liquers-axum` `basic_server` example does, with `LIQUERS_STARTUP_AUDIT=1`). How to choose a
policy is in [`guides/DEPENDENCY_CONSISTENCY_GUIDE.md`](../guides/DEPENDENCY_CONSISTENCY_GUIDE.md).

**Example.** A chain `l0 ← l1 ← l2 ← l3` in `data/`, where only `l0` runs `make_text`. Its
implementation version changed between runs; `l2` recorded `l1` and `upper`, never `make_text`.

| After the restart | `Explicit` | `OnLoad` | `Explicit` + startup audit |
|---|---|---|---|
| Evaluate `l2` | Served as stored (`l1` unknown, so trusted) | Refused: the walk `l1 → l0` finds `make_text` v1 ≠ v2. `l0`, `l1`, `l2` recomputed | Recomputed: the audit expired `l0..l3` in the store |
| Then evaluate `l0` | `l0` refused (its own `make_text` record), recomputed; its new version expires `l1`, `l2` through the loaded edges | — | — |
| Then `admin/audit/data/l3.txt` | Finds the gap `l0` in `l3`'s upstream closure, expires `l1..l3` | — | — |

The tests are `restart_*`, `audit_*`, `per_key_audit_*` and `startup_store_audit_*` in
`liquers-core/tests/dependency_audit_integration.rs`.

## Detailed evaluation flows

The flows below describe the most complex paths first. Simpler paths skip the marked steps.

### Flow A: queued keyed asset with pure-key delegation and a queued child

This is the F-1 path.

1. **Submit parent**
   - `DefaultAssetManager::get()` or `get_asset()` obtains/creates parent asset `A`.
   - `JobQueue::submit(A)` either starts `A` immediately or marks it `Submitted`.
   - `JobQueue::run()` wakes via `Notify`, collects candidate jobs without awaiting while holding
     the queue mutex, marks selected jobs `Processing`, and spawns `A.run()`.

2. **Start evaluation**
   - `A.run()` calls `evaluate_and_store()` / `evaluate_recipe()`.
   - `evaluate_recipe()` checks whether the current recipe's key maps to another asset. If it maps
     to `A` itself, this is the normal self-recipe path and steps 3-8 are skipped.

3. **Discover delegated child**
   - `evaluate_recipe()` finds child asset `B` registered as the owner of the key in `A`'s recipe.
   - `record_dependency_on_asset(B)` computes the child `DependencyKey` and compares it with `A`'s
     own. In this flow they are equal — `B` was looked up with `A`'s key — so the two assets are
     one graph node — compared by construction-time key, not by the owner's mutable resolved
     recipe — so nothing is recorded and `Ok(())` is returned. See "Delegation is a hand-off, not
     a dependency".
   - For any *other* caller, where the keys differ, the recorder behaves as documented in the
     glossary: it finds the best available version (child metadata version, `DependencyManager`
     version, or `Version::unknown()`), upserts the parent metadata dependency, and — if parent `A`
     is keyed — checks `would_create_cycle(A, B)` before `DependencyManager::add_dependency(A, B,
     version)`. The edge is recorded either way; `add_dependency` no longer compares versions at
     all, so an unknown version costs only the precision of a later `register_version`, which
     cannot spare an unknown-expecting dependent.

4. **Enter dependency wait**
   - If `B.poll_state()` is `None`, `A.enter_dependencies(B)` sets `A` to
     `Status::Dependencies`, writes the metadata status, logs the wait, and sends
     `StatusChanged(Dependencies)`.
   - While this status is active, `A.poll_state()` returns `None` even if stale data happens to be
     present.

5. **Deadlock guard for queued child**
   - If `B.status()` is `Submitted` or `Dependencies`, the parent path claims `B` and runs it. The
     queued manager runs it in a task of its own and awaits it, so a chain of such runs does not
     nest on one stack; the inline manager runs it in place.
   - This step is skipped when `B` is already ready, already processing elsewhere, or already
     terminal.
   - This is the concrete F-1 fix for queue-capacity deadlocks: a child that could not acquire a
     queue slot can still run to completion.

6. **Child completion**
   - `B.run()` follows the same evaluation machinery recursively. If `B` delegates again, steps
     3-6 repeat for the next child.
   - On success, `B` reaches `Ready`/`Volatile`/another data-bearing state and notifies waiters.
   - On failure, `B.run()` returns an error.

7. **Propagate child result**
   - If the child run failed, the wait returns the child's error to `A`'s evaluation; `A`'s
     run then fails (`Error`) or, for a cancellation, ends `Cancelled` — unless `A`'s command
     handles the error.
   - Otherwise `A` calls `B.get()` and obtains the child state. If `get()` returns an error,
     parent evaluation returns a dependency-context error.

8. **Leave dependency wait and finish parent**
   - `A.leave_dependencies_for_resubmit()` changes `Dependencies` back to `Submitted` before final
     completion.
   - `evaluate_recipe()` returns the delegated state. `evaluate_and_store()` stores it on `A`,
     finalizes status/expiration, persists if needed, and registers finished non-volatile metadata
     dependencies with `DependencyManager::track_asset()`.

### Flow B: queued or immediate command uses `Context::evaluate()` at runtime

This is the runtime dependency path for commands that discover dependencies while running.

1. **Command receives `Context`**
   - Both queued recipe evaluation and immediate evaluation create a `Context` for the current
     asset.
   - The context owns a shared `pending_dependencies` vector, also shared with cloned contexts.

2. **Command requests dependency**
   - The command calls `context.submit(query)` (start, return the asset), `context.evaluate(query)`
     (`submit`, then drain the local queue) or `context.get_dependency_state(query)` (`submit`,
     then `wait_for_dependency`). `submit` is not lazy. When it returns, the dependency has
     finished on the inline manager; has started on a queued manager with capacity; and, on a
     saturated queued manager, is queued on this asset's local queue (`Submitted`), to start at
     the first `wait_for_dependency` or `evaluate` drain (`SUBMIT-IS-NOT-LAZY-ON-ANY-MANAGER`).
   - `Context::evaluate()` gets the current asset key when available.
   - If current and dependency keys are known, it calls
     `DependencyManager::would_create_cycle(current, dependency)` before recording the edge.

3. **Obtain child asset**
   - `Context::evaluate()` calls `manager.get_asset(query)`, which creates/submits or returns the
     dependency asset.
   - If the dependency is already data-bearing, steps 5-6 are skipped.

4. **Record pending dependency**
   - `Context::evaluate()` computes the dependency key and version.
   - Missing versions are represented as `Version::unknown()`. The version read at *schedule* time
     is taken before the dependency has evaluated, so for an ordinary recipe chain it is unknown;
     `Context::get_dependency_state` upgrades the record with the dependency's settled version once
     the wait completes, using the key the scheduler handed back rather than one derived at the
     wait — a differently-derived key would write a second record instead of upgrading the first.
     A command that calls `Context::evaluate` or `Context::submit` and awaits `AssetRef::get`
     directly bypasses that upgrade and keeps an unknown record, and also bypasses the
     stale-dependency policy: `get` fails on an expired dependency.
   - `Context::add_dependency(record)` upserts into `pending_dependencies`; if a known version is
     already present, a later unknown observation is ignored instead of downgrading it.
   - If the current asset is keyed, `add_dependent_asset()` also records the current asset as an
     untracked dependent of the dependency key.
     An untracked dependent is held weakly, and the key's list is pruned of dropped and duplicate
     entries as it grows, so it holds at most about twice the key's live dependents (plus 16), and
     its allocation shrinks again once most of those dependents are dropped.

5. **Enter dependency wait**
   - The command waits with `context.wait_for_dependency(&child)`, which delegates to
     `AssetManager::wait_for_dependency`; while it waits, the current asset is observable as
     `Status::Dependencies`. A dependency that expired meanwhile is used as it stands and the
     current asset finishes `Expired` with `Direct { StaleDependency { dependency } }`. Both
     built-in managers apply this policy.

6. **Drain runtime dependencies**
   - Queued `evaluate_recipe()` drains `context.take_pending_dependencies()` after recipe execution
     and merges the records into the produced metadata.
   - Immediate `evaluate_immediately()` does the same before publishing `ValueProduced`.
   - The legacy interpreter-level `evaluate()` helper also drains pending dependencies into the
     returned `State` metadata.
   - If no runtime dependencies were recorded, this drain is a no-op.

7. **Finalize**
   - The asset eventually reaches a data-bearing status, `Error`, or `Cancelled`.
   - For non-volatile ready assets, `DependencyManager::track_asset()` loads persisted metadata
     dependencies back into the graph.

### Flow C: static plan dependencies

This path handles dependencies known before command execution.

1. `recipe.to_plan()` builds a plan.
2. `finalize_plan()` performs static dependency analysis (`analyze_plan_dependencies`, see
   §What a dependency record holds) and seeds `Context::pending_dependencies` with the plan's
   **direct** dependencies.
3. If the plan's query is keyed, `AssetManager::register_plan_dependencies()` registers every
   direct plan edge in `DependencyManager`, with the dependency's registered version or, when it
   has none yet, `Version::unknown()`. The unknown edge is what lets a later registration (a
   listing, a value) expire the dependent, and what an audit resolves.
4. Later runtime dependency drains merge these static records with runtime records. Duplicate keys
   are represented once, and known versions are preserved over unknown versions in the context
   pending-dependency path.

### Flow D: cancellation and failures while waiting

1. Cancellation of an asset in `Dependencies` is handled like cancellation from `Processing`: the
   request drops the asset's suspended evaluation and it transitions to `Cancelled`.
2. The dependency asset is not cancelled; it may be needed by other assets. On the queued manager a
   claimed dependency runs in a task of its own, so dropping the cancelled parent detaches it and it
   finishes normally, without running again. A claim that is dropped mid-run (a panic, or a run
   driven in place by a dropped future) still re-parks the dependency through its `Drop`.
3. Dependency failures propagate as errors returned from `wait_for_dependency` (the delegation path,
   `context.wait_for_dependency(&child)`, `context.get_dependency_state`). The wait restores the
   parent from `Dependencies` to `Processing` and returns; the parent's run decides its status.
4. **Cascade.** A dependency that ended `Cancelled` makes the wait return the dependency's recorded
   cancellation error unchanged (its `query` names the asset whose cancel was requested, at any
   depth), or one built for the dependency when it recorded none. Unless the parent's own cancel
   was requested, the parent logs one warning `Dependency <dep> was cancelled; root cause: <root>`.
   Propagated, the error ends the parent `Cancelled`; handled by its command, the parent finishes
   normally. A shared dependency's cancel reaches every waiter.
5. `Status::Dependencies` itself is never terminal and never exposes data.

## Function glossary

- `Context::evaluate(query)`: runtime dependency entry point for commands. It requests/submits the
  dependency asset, records a pending dependency, performs graph-cycle checks when possible, and
  enters `Status::Dependencies` if the child is not ready.
- `Context::submit(query)`: schedules and records a dependency and returns its asset without
  waiting; the dependency has already started.
- `Context::wait_for_dependency(&asset)`: waits on behalf of the current asset, applies the
  stale-dependency policy, and upgrades the record `submit` wrote to the settled version.
- `Context::add_dependency(record)`: pending dependency upsert helper. It preserves a known version
  over a later `Version::unknown()` observation.
- `Context::take_pending_dependencies()`: drains runtime/static dependency records for metadata
  assembly after evaluation.
- `AssetRef::record_dependency_on_asset(child)`: direct asset dependency recorder used by pure-key
  delegation. It updates parent metadata and keyed `DependencyManager` edges — **except** when
  parent and child resolve to the same `DependencyKey`, which is one graph node and therefore a
  hand-off with nothing to record. Identity is the construction-time key
  (`bound_key_candidate()`), not the mutable resolved recipe.
- `AssetRef::enter_dependencies(child)`: status/metadata/notification helper for entering the
  dependency wait state.
- `AssetRef::leave_dependencies_for_resubmit()`: helper for leaving `Dependencies` before parent
  evaluation finishes or is resubmitted.
- `AssetRef::cancelled_dependency_cause(&dependency)`: the error a wait for a cancelled dependency
  returns, plus the parent's cascade warning (Flow D step 4).
- `DependencyManager::audit_version(key, version)` (crate): records `version` and expires every
  dependent that does not positively match, also on a first observation; returns the expired set
  and the direct findings.
- `DependencyManager::stale_edges(key, version)` (crate): the direct edges `version` contradicts.
  Read-only.
- `DependencyManager::register_written_version(key, version)` (crate): the write path's
  registration. A first registration counts as a change, so dependents whose edges record another
  version expire; an unchanged entry expires nothing.
- `DependencyManager::observe_version(key, version)` (crate): fill an empty entry with a version
  just confirmed against the store, expiring nothing (the `on_load` check).
- `AssetManager::stored_dependency_state(dep_key)`: the stored-records walk (§Consistency
  policies). `StoredDependencyState::{Known, Confirmed, Stale, Unresolvable}`.
- `AssetManager::trigger_dependency_audit_store(root, mode)`: the store (startup) audit.
- `DependencyManager::missing_versions_for(key)` (crate): the gaps in `key`'s upstream closure,
  walking through known versions.
- `DependencyManager::register_version(key, version)` (crate): the evaluation path's
  registration. A change expires what does not positively match; a first registration expires
  only edges recording a concrete, other version.
- `analyze_plan_dependencies(envref, plan, initial_cwd)` (crate, `plan.rs`): the plan analysis.
  It records direct dependencies and applies the transitive summary (§What a dependency record
  holds).
- `AssetManager::dependency_version(dep_key)`: the current version of a `-R/` key (`version`) or a
  `-R-dir/` key (listing version), without evaluating; any other key answers 0.
- `AssetManager::refresh_listing_version(dir)`: recompute and register a listing version iff one
  is registered; cascades with `Updated` when it moved; continues to the ancestors whose
  membership the write can have changed. Never takes `key_mutation_lock`.
- `DefaultAssetManager::with_capacity(capacity)`: constructs a manager with configurable queue
  capacity, used to exercise F-1 capacity-sensitive paths.
- `DefaultAssetManager::shutdown()` and `JobQueue::shutdown()`: stop background queue/expiration
  tasks.

## Non-blocking dependency scheduling (2026-07-15)

Dependency evaluation is now non-blocking and deadlock-free (see
`specs/design/dependency-scheduling/`). Key points for status semantics:

- A parent waiting for a dependency follows the truthful flow
  `Processing → Dependencies → Processing`: it enters `Status::Dependencies` only at
  drain/wait time (via `AssetRef::leave_dependencies_and_resume`, the resume
  counterpart of `enter_dependencies`), not eagerly at schedule time. `Status::Dependencies`
  remains the sole waiting status and carries no data (`poll_state()` is `None`).
- "Who runs an asset" is a single atomic decision: `AssetRef::try_claim_for_run`
  transitions a not-yet-running asset to `Processing` under one lock and hands out a
  `RunClaim`; `run()` is only ever called by a claim holder (execute-once). A claim
  dropped mid-run (cancelled parent) re-parks the asset as `Submitted` and re-submits it.
- Dependencies are scheduled without occupying a parent's queue slot: they start
  immediately when capacity allows, else park on the parent's local queue and are
  drained from the parent's own future, each in a task of its own that the parent awaits
  (`AssetManager::wait_for_dependency` drains + direct-claims before ever blocking). Cancelling a parent never cancels its
  dependencies.
- Schedule-time cycle detection (`DependencyManager::register_scheduled_dependency`,
  keyed-expansion model) rejects dependency cycles with `Error::dependency_cycle`
  instead of hanging.

## Evaluation session (2026-10-12)

One evaluation runs each dependency at most once (`specs/design/dependency-resolved-once-per-evaluation/`,
`liquers-core/src/evaluation_session.rs`). Every request for a dependency goes through
`Context::schedule_dependency_asset_with_key`, which resolves it through the evaluation session of
the run that asks. The plan pre-pass, the step that reads the dependency, and a command's `submit`,
`evaluate` and `get_dependency_state` all go through it.

1. **Begins** when an asset's run starts without belonging to a session: work requested from
   outside any evaluation (`EnvRef::evaluate`, `AssetManager::get`, `get_asset`, `apply`,
   `apply_queued`). A dependency resolved for a run, and an ad-hoc `Context::apply` (through
   `AssetManager::apply_for`), stay in the caller's session.
2. **Belongs:** a run belongs to the session that scheduled its asset, whoever starts it: a spawned
   task, the queue's worker loop or a drain. The built-in managers hand the parent's session to a
   dependency before it can start (`AssetRef::adopt_evaluation_session`).
3. **Pins:** the first resolution of a dependency in a session fixes the asset, whether or not it is
   in a manager map. Every later request for that dependency in the session gets that asset,
   whatever its status: a failed dependency fails its dependents without running again, and a
   volatile dependency has one value. Identity is the `DependencyKey` of the CWD-resolved query.
4. **Refreshes only at first resolution:** the stale-terminal refresh of `get_dependency_asset`
   (`Error`, `Cancelled`, `Volatile`, `Expired` → a fresh asset) happens on a session's first
   request. A dependency that expires later in the session is used stale, and the dependent is
   marked expired (Flow B's execution-time policy).
5. **Joining:** an asset already being evaluated in another session is waited for, not restarted.
   Accepted limit: a session that joins `a` and also resolves `a`'s failed upstream itself
   refreshes that upstream, so it can see a failed `a` next to a fresh upstream.
6. **Ends** when its last run finishes. Running `Context`s hold it strongly; assets hold it weakly.
   A later evaluation therefore runs a failed or volatile dependency again.

The plan pre-pass stops at a dependency that has already failed when it is scheduled. The rest of
the plan is not scheduled, and the dependency's own error is returned.

**Depth.** The queued manager runs every locally queued dependency in a task of its own (step 5).
The inline manager, which cannot spawn, primes a cold top-level asset's static upstream bottom-up
before running it (`ImmediateAssetManager::prime_upstream`):
- the walk goes top-down and stops at keys that are already available;
- it evaluates the rest in post-order, each pinned in the session;
- a failure stops the evaluation with that key's own error.

Either way, the depth of a cold chain's evaluation no longer grows with the chain. Still open: on
the inline manager, the part of a chain upstream of a dynamic or volatile dependency, which
priming cannot see (`INLINE-MANAGER-DYNAMIC-DEPENDENCY-CHAIN-NESTS`).

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-22 | §Current contract: a cascade reaching a running dependent supersedes it on new content, or marks it stale, instead of being dropped (`CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED`). | phase-5, `design/cancel-superseded-evaluations/` |
| 2026-11-17 | Recipe keys are versioned: a keyed asset records its own recipe, `-R-recipe/K` carries a hash of the recipe, a write into a folder re-resolves its recipes, and recipe keys are store-resolvable for `on_load` and audits. | `design/recipe-dependency-versions/` |
| 2026-11-03 | Folder-listing bullet: the root listing's dependency key is `-R-dir` (the root key's `-R`), and old `-R-dir/` / `-R/` records are mapped to it on load. | `design/root-listing-dependency-key-spelling/` |
| 2026-10-27 | Stale-at-birth: a dependency recorded through `Context::add_dependency` is compared with the map at completion and again once the edges exist. | `design/runtime-dependency-record-superseded-check/` |
| 2026-10-27 | An uncached keyed write re-checks its recorded inputs and expires the stored copy when one was superseded during the run. | `design/uncached-write-back-rechecks-dependency-versions/` |
| 2026-10-18 | §Current contract, folder-listing bullet, and glossary: `refresh_listing_version` climbs to the ancestors whose membership a write that creates or empties a folder changed. | `design/new-folder-write-ancestor-listing-refresh/` |
| 2026-10-18 | Flow B step 4: an untracked dependent list is pruned of dropped and duplicate entries as it grows, bounded by about twice its live dependents. | `design/dependent-asset-weak-reference-pruning/` |
| 2026-10-17 | §What a dependency record holds: a non-keyed dependency's run-time records are inherited by its dependent; row for records a command adds at run time. | `design/search-read-dependencies/` |
| 2026-10-12 | New §Evaluation session (one asset per dependency per evaluation; the pre-pass stops at a failed dependency; depth independent of chain length). F-1 bullet, Flow A step 5 and step 7, Flow D item 2 and §Non-blocking dependency scheduling: a locally queued dependency runs in a task of its own on the queued manager. | phase-5 (`design/dependency-resolved-once-per-evaluation/`) |
| 2026-10-09 | Flow D: cascade cancellation, the wait no longer sets the parent's status (`fail_due_to_dependency` removed); the delegation description and glossary follow. | phase-5 (`design/asset-cancellation-outcome/`) |
| 2026-10-08 | New §What a dependency record holds (records are direct; analysis summary versus record; what a fast-track load contributes) and §Consistency policies (`Explicit` / `OnLoad` compared, the stored-records walk, the startup store audit, the restart example). Current contract: `OnLoad` resolves unknown dependencies with the walk, recursively; audits resolve gaps through the walk and the per-key audit covers the upstream closure; `register_version` expires an edge recording a concrete, other version on a first registration. Flow C step 2 and the glossary updated. | phase-5 (`design/dependency-chain-analysis-cost/`) |
| 2026-10-07 | §Current contract: an edge recorded against a version the map has already replaced marks the dependent stale (the stale-dependency route); the folder-listing bullet no longer names the window as uncaught. Flow B step 2: what `submit` leaves behind on each manager, including the saturated queued manager, which parks the dependency on the local queue. | phase-5 (`design/dependency-edge-superseded-version/`, `design/submit-eagerness-documentation/`) |
| 2026-10-04 | Review fixes on orest-d/liquers#75: writes register through `register_written_version` (a first registration is a change); `on_load` records a version it confirmed; `makedir` / `removedir` refresh the parent listing; the directory step versions the read that built its value and re-reads once registered. | phase-5 |
| 2026-10-02 | Reviewed against `design/dependency-audit-and-expiry-provenance/`. Current contract: versions are `from_content`; the "never / policy not expressible" bullet replaced by audits on first observation (`audit_version`), `AuditMode::ReportOnly` / `AuditFinding`, `DependencyAuditPolicy` (`explicit` / `on_load`) and folder-listing (`-R-dir/`) versions with their refresh. Flow B uses `submit` / `wait_for_dependency`; Flow C records an unknown edge for an unversioned plan dependency; glossary gains `submit`, `wait_for_dependency`, `audit_version`, `stale_edges`, `dependency_version`, `refresh_listing_version`. | phase-5 |
| 2026-09-27 | Reviewed against `design/record-streams/` Phase 5. Current contract gains two bullets from its review fix: a `cached: false` keyed asset stays its key's graph node through `bound_owner_key` when no other asset is registered, and `expire_dependencies_result` marks the stored copy of an expired key no registered asset holds `Expired` (from `Ready`/`Override` only). The rest of the contract was not re-verified beyond what these touch. | phase-5 |
| 2026-09-06 | Computed keyed assets now carry a concrete version, assigned atomically with their status; `add_dependency` records without verifying and the graph does no I/O; verification moves to opt-in `trigger_dependency_audit*` with a default of never; edges carry the dependent's expected version so a change expires only what it provably affects; `Version(0)` means "unknown" and nothing else. Current-contract bullets rewritten, Flow A step 3 and Flow B step 4 corrected. | `specs/design/keyed-expiry-cascade-fix/` |
| 2026-08-12 | Delegation no longer records a dependency: two assets sharing a key are one graph node, compared by construction-time key rather than by the mutable resolved recipe (PR 32 review). New section "Delegation is a hand-off, not a dependency"; F-1 bullet, Flow A step 3 and the `record_dependency_on_asset` glossary entry corrected. Reviewed only for the delegation-recording claim — Flow A steps 5, 7 and 8 still describe the pre-2026-07-15 wait mechanics and are superseded by "Non-blocking dependency scheduling"; not re-verified here. | `specs/design/keyed-delegation-hand-off/` |
| 2026-07-15 | Last substantive edit, carried into `reference/` unchanged. Not reviewed against the implementation since. | migration |
