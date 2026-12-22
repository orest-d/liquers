# Phase 2: Solution & Architecture — cancel-superseded-evaluations

## Overview

The expiry cascade (`AssetManager::expire_dependencies_result`) stops ignoring a running keyed
asset. When the cascade reaches one through a dependency its run has already **consumed** (its own
recipe version, or a dependency it waited for), the manager **supersedes** the run at once: it
unmaps the asset from its key, so the next `get` builds a fresh asset with the current recipe and
inputs, and then applies the stale-run policy to the old run. A run that started less than
`stale_run_cancel_window` ago is cancelled with the existing `cancel_for_replacement`. An older run
is **detached**: it keeps running, but it will finish `Expired`, write nothing and register nothing.
Each manager holds at most one detached run per key. A further supersession cancels the newer run
(AC-5), and the key's next `Ready` result, `set` or `remove` cancels the detached one (AC-6).

Rejected alternatives:

- **Mark at cascade time, act at finalization** (the folded `cascade-marks-in-flight-dependent-stale`
  design): it is correct, but the stale run keeps its slot and its map entry until it ends, which is
  the delay this design removes.
- **Decide from the dependency graph's edges alone**: an edge can be left over from a previous run
  (`EVALUATION-KEEPS-DROPPED-DEPENDENCY-EDGES`), and then a run that has not read the input yet
  would be cancelled. The consumed set below is what the run itself has read.
- **A new `AssetNotificationMessage` variant for "superseded"**: the enum is public and matched
  explicitly in `liquers-lib`. `Removed` already means "request the key again for a fresh asset",
  which is what a subscriber should do.
- **A per-recipe window**: rejected by Orest (2026-12-22). The asset manager owns the policy.

## Revisions during implementation (2026-12-22)

- **Recipe changes are checked directly.** A run's edge to its recipe enters the graph only when
  the run completes, so the cascade never reaches a running asset through it.
  `register_recipe_version` compares the new version with `AssetData::consumed_recipe_version` of
  the key's mapped asset and calls `supersede_key_asset` itself.
- **`consumed` holds what was read, with its version** (`Vec<DependencyRecord>`), recorded in
  `Context::wait_for_dependency_recording` (and the hand-off and own-recipe paths), not in
  `Context::add_dependency`, which also records planned dependencies before they are read. A change
  supersedes the run only if the run read a known, different version (`AssetData::consumed_stale`);
  a recorded unknown version is no evidence, and the completion-time check stays as the net.
- **Only content changes supersede** (`is_content_change`: `Updated`, `UpdatedInStore`). Other
  causes mark a running dependent stale (`AssetRef::mark_stale_if_running`), preserving the
  stale-dependency policy's guarantee against re-execution loops (Phase 1 AC-10).
- **Not-started assets are left alone** (Phase 1 AC-2).
- `DetachedRuns`' methods are `pub` (an external manager can use the same type), plus `all()` for a
  future shutdown.

## Known-Issue Preflight

| Issue | Status | Priority | Impact on this design | Fix first? | Blocking? | Action |
|---|---|---|---|---|---|---|
| `CASCADE-TO-AN-IN-FLIGHT-DEPENDENT-IS-DROPPED` | draft | P2 | merged source (AC-10) | — | no | closed by this design |
| `EVALUATION-KEEPS-DROPPED-DEPENDENCY-EDGES` | draft | P3 | stale edges could over-cancel | no | no | designed around: consumed set |
| `keyed-run-replaces-dependency-edges` (design) | in_review | P3 | shrinks the stale edges | no | no | independent; either order |
| `WEB-CANCELLATION-INERT` | accepted | P3 | inline manager on wasm finishes before any cascade | no | no | AC-9 holds trivially there |
| `environment-orderly-shutdown` (design) | in_review | P3 | must also cancel detached runs | no | no | noted for that design (Risks) |

## Interfaces

**Configuration** (`liquers-core/src/environment_builder.rs`, serde, so it is read from
`assets:` in the configuration document):

```rust
pub struct AssetManagerOptions {
    // ...existing fields...
    /// Milliseconds. A superseded run younger than this is cancelled, an older one detached.
    /// `None` = `DEFAULT_STALE_RUN_CANCEL_WINDOW_MS` (10 000); `Some(0)` = always detach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_run_cancel_window_ms: Option<u64>,
}
pub const DEFAULT_STALE_RUN_CANCEL_WINDOW_MS: u64 = 10_000;
impl AssetManagerOptions {
    pub fn with_stale_run_cancel_window(mut self, window: std::time::Duration) -> Self;
}
```

The field is an integer, so `AssetManagerOptions` keeps its `Eq` derive. Both built-in managers
store the window as a `std::time::Duration`.

**`AssetManager` trait** (`liquers-core/src/assets.rs`). Each new method is sync, with a default,
so external managers keep compiling:

```rust
/// The stale-run policy's window. Default: `DEFAULT_STALE_RUN_CANCEL_WINDOW_MS`.
fn stale_run_cancel_window(&self) -> std::time::Duration;
/// Where detached runs are kept. Default `None`: this manager never detaches, so every
/// superseded run is cancelled.
fn detached_runs(&self) -> Option<&DetachedRuns<E>> { None }
```

**New type** (`assets.rs`, public because the trait names it, no serde):

```rust
/// At most one detached run per key (AC-5). A std `Mutex`, locked only for a sync
/// insert/take and never across `.await`, as `ImmediateAssetManager`'s maps are.
pub struct DetachedRuns<E: Environment> {
    runs: std::sync::Mutex<HashMap<Key, AssetRef<E>>>,
}
impl<E: Environment> DetachedRuns<E> {
    pub fn new() -> Self;
    pub(crate) fn has(&self, key: &Key) -> bool;
    /// Insert `run` for `key` unless one is there; returns `false` when one is.
    pub(crate) fn try_insert(&self, key: &Key, run: AssetRef<E>) -> bool;
    pub(crate) fn take(&self, key: &Key) -> Option<AssetRef<E>>;
    /// Remove the entry only when it is `asset_id` (a detached run that finished).
    pub(crate) fn remove_if(&self, key: &Key, asset_id: u64) -> bool;
}
```

A poisoned mutex is recovered with `into_inner` on the `PoisonError` (no `unwrap`).

**`AssetData`**, private fields:

- `run_started: Option<chrono::DateTime<chrono::Utc>>`. `AssetData::set_status` sets it on the first
  move into `Dependencies` or `Processing`, and clears it on a move back to `Recipe` (an abandoned
  inline run). It uses `chrono` because `std::time::Instant` panics on wasm32.
- `consumed: Vec<DependencyKey>`: the run's own recipe key (pushed where `evaluate_recipe_outcome` records
  `own_recipe_record`) and every dependency pushed by `record_dependency_on_asset`. Deduplicated.
- `detached: bool`.

**`AssetRef`**, crate-private:

```rust
/// Whether the run has consumed `via`, and how long ago it started. Read under one lock.
pub(crate) async fn stale_run_facts(&self, via: &DependencyKey) -> StaleRunFacts;
/// Detach: close the metadata saver, set `detached`, note `via` as the stale dependency, and
/// log it. The run goes on; finalization ends it `Expired` without persisting or tracking.
pub(crate) async fn detach_for_replacement(&self, via: DependencyKey) -> Result<(), Error>;
```

`StaleRunFacts { status: Status, consumed: bool, started: Option<DateTime<Utc>> }` is a
crate-private struct.

**Policy function** (crate-private, `assets.rs`), called by `expire_dependencies_result` for every
keyed dependent found mapped:

```rust
async fn supersede_key_asset<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M, key: &Key, asset: AssetRef<E>, via: &DependencyKey, reason: ExpiryReason,
);
```

It matches the status explicitly:

- `None | Recipe | Submitted`: unmap the asset (`remove_key_asset_if`), then `cancel_for_replacement`
  and `notify_removed` (AC-2). `cancel` already ends a `Submitted` asset `Cancelled` before it runs.
- `Dependencies | Processing | Partial`, with `via` not consumed: nothing happens (folded AC-3).
- `Dependencies | Processing | Partial`, with `via` consumed: unmap, then
  - if `detached_runs()` is `None`, or the age is under the window, or `has(key)` (AC-5): cancel,
    with `cancel_for_replacement` + `notify_removed` (AC-3, AC-5);
  - otherwise: `detach_for_replacement` + `try_insert` + `notify_removed` (AC-4).
- Every other status: `mark_expired_status`, as `expire_without_cascade` does today.

Non-keyed dependents in `expired.assets` that are running are only marked (they get the stale route
at finalization), as the folded design specified. This design does not cancel them.

**Finalization** (`complete_evaluation`):

- a `detached` asset takes the stale route (`Expired`, `Direct { StaleDependency }`) and returns
  before `persist_with_status_tracking`, `track_keyed_asset` and the cascade. It also calls
  `detached_runs().remove_if(key, id)` (AC-7).
- a keyed, non-detached run that finishes `Ready` calls `take(key)` and cancels the detached run
  it returns (AC-6).

`set_binary`, `set_state` and `remove` call `take(key)` and cancel the detached run as well.

Sync or async: the trait accessors and `DetachedRuns` are sync (a brief map operation). Everything
that touches an asset's `data` lock is async, as today.

## Integration Points

- `liquers-core/src/assets.rs`:
  - `AssetData` fields; `AssetData::set_status`; `AssetRef::record_dependency_on_asset`;
    `evaluate_recipe_outcome` (where `own_recipe_record` is set);
  - `AssetManager::expire_dependencies_result` (default body);
  - `complete_evaluation`; `finalize_status_with_version` (detached → stale route);
  - `DefaultAssetManager` and `ImmediateAssetManager`: fields `detached_runs`,
    `stale_run_cancel_window`, the two accessors, and `set_binary` / `set_state` / `remove`;
  - new `DetachedRuns`, `supersede_key_asset`, `AssetRef::stale_run_facts`,
    `AssetRef::detach_for_replacement`.
- `liquers-core/src/environment_builder.rs`: the option, its builder method, and passing it to both
  managers' constructors (as `job_capacity` and `dependency_audit` are passed).
- `liquers-core/src/environment_config.rs`: no change. The `assets:` section deserializes
  `AssetManagerOptions`.
- `liquers-lib`, `liquers-py`, `liquers-web`: no code change. `AppRunner` already re-subscribes on
  `Removed` (`liquers-lib/src/ui/runner.rs`).

## Error Handling

No new failure modes and no new error constructors:

- a cancelled run ends with the existing `Error::cancelled` cause from `own_cancellation_cause`,
  with the verb `"superseded"`;
- `cancel_for_replacement` and `detach_for_replacement` errors (a status conflict when the run
  finished in between) are logged with `eprintln!` and dropped, as cascade refusals are today. A run
  that finished in between is then a finished dependent, and the existing `Ready` branch
  re-expires it on the next cascade.

## Relevant Commands

None: no command, namespace or registry change. Commands observe the behaviour through
`Context::is_cancelled`.

## Documentation Architecture

| Path | Kind | Change |
|---|---|---|
| `specs/reference/ASSETS.md` | reference | new section "A run that goes stale": supersession, consumed set, window, detached runs, at most two per key; §Why an asset is `Expired` (StaleDependency row) |
| `specs/reference/ASSET_LIFECYCLE.md` | reference | a running keyed asset can leave the map (superseded); `Removed` sent on supersession |
| `specs/reference/DEPENDENCIES_STATUS.md` | reference | §Current contract: a cascade reaching a running dependent |
| `specs/reference/ENVIRONMENT_CONFIG.md` | reference | `assets.stale_run_cancel_window_ms` row and example |
| `specs/guides/ASSET_MANAGER_IMPLEMENTATION_GUIDE.md` | guide | `detached_runs` / `stale_run_cancel_window` defaults, and what an external manager gets without them |
| `specs/guides/COMMAND_DESIGN_GUIDE.md` | guide | a long command polls `is_cancelled`, or a superseded run holds its slot |
| `liquers-core/src/assets.rs` module doc | API doc | *main components* (DetachedRuns, policy) and *related concepts* (cancellation, expiry) |
| `liquers-core/src/environment_builder.rs` module doc | API doc | *main components*: the new option |
| `docs/guides/rust/07-assets.md` | user guide | cancellation section: stale runs |
| `docs/guides/python/08-environment.md` | user guide | the configuration field in the `assets` table |

Proposed `affects_docs`: the four references and two guides above. Links: none new in
`specs/README.md`.

## Risks

| Assessment | Finding |
|---|---|
| Files likely to change | `liquers-core/src/assets.rs`, `environment_builder.rs`; the docs above |
| Crates and workflows affected | `liquers-core`; behaviour reaches `liquers-lib`, `liquers-py` and DPL unchanged |
| Existing tests likely to change | `test_dependency_expiring_during_parent_evaluation_is_allowed` (non-keyed parent: unchanged, re-run it); tests that rewrite a recipe while its key runs and expect the old run's `Ready` |
| New validation | unit tests per AC on both managers (Phase 3); `bash scripts/check-build-matrix.sh` for wasm32 (`chrono` time, std `Mutex`) |
| Compatibility / data / concurrency / performance / security | **Locks**: the cascade must not take `key_mutation_lock` (callers may hold it; "the cascade takes no `key_mutation_lock`"). It unmaps with the atomic `remove_key_asset_if` and takes each asset's `data` lock alone, as `mark_expired_status` does today. **Races**: the status test and the detach/cancel happen under the asset's `data` write lock; a run that finished in between is handled by the `Ready` branch. **Performance**: one `Vec` push per recorded dependency, and one std-mutex map operation per supersession. **Data**: a detached run never writes; its log lines stop at detach (saver closed). **Shutdown**: `environment-orderly-shutdown` must cancel `detached_runs` too (a note is added to that design). |
| Recovery | revert the `expire_dependencies_result` call site: the cascade then ignores running assets as today, and the new fields go unused |
| Certainty and open questions | High for the mechanism (it reuses `cancel_for_replacement`, the stale route and `Removed`). Assumption to confirm at the gate: subscribers get `Removed` for a detached run too, and anyone who wants its value keeps the `AssetRef` and reads it after it ends `Expired` (`poll_state_any_status`) |
