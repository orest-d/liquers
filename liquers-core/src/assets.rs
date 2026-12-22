//! Runtime assets, evaluation scheduling, and keyed asset operations.
//!
//! # Core model
//!
//! Liquers uses three layers:
//!
//! 1. [`ValueInterface`] represents typed data.
//! 2. [`State`] combines a value with [`Metadata`].
//! 3. An asset represents a state that may already exist, be scheduled, be under
//!    evaluation, or be recoverable from a [`Recipe`].
//!
//! [`AssetData`] is the mutable runtime record. [`AssetRef`] is a cloneable strong
//! handle backed by `Arc<RwLock<AssetData<E>>>`; its clones identify the same
//! runtime asset and share status, data, metadata, and notifications. A
//! [`WeakAssetRef`] does not keep the asset alive.
//!
//! Most applications should obtain an `AssetRef` from
//! [`EnvRef::evaluate`](crate::context::EnvRef::evaluate) or an [`AssetManager`].
//! Direct `AssetData` access is primarily framework infrastructure.
//!
//! # Main components
//!
//! - [`AssetManager`]: builds and owns every asset ([`get_asset`](AssetManager::get_asset),
//!   [`get`](AssetManager::get), [`apply`](AssetManager::apply),
//!   [`closure_asset`](AssetManager::closure_asset)).
//! - [`AssetRef`]: the handle a caller reads, waits on and cancels.
//! - [`ClosureAsset`]: an ad-hoc asset that runs a Rust closure with an asset's context.
//! - [`DefaultAssetManager`] (queued, native) and [`ImmediateAssetManager`] (inline, wasm32).
//! - [`DetachedRuns`]: a manager's detached runs, at most one per key (the stale-run policy).
//!
//! # Where it is used
//!
//! - [`EnvRef::evaluate`](crate::context::EnvRef::evaluate) and
//!   [`interpreter`](crate::interpreter), which plan a query and evaluate it through the manager.
//! - [`Context`], whose nested evaluations and dependency waits go through the asset of the
//!   running command.
//! - The servers and bindings that expose assets: `liquers-axum`'s asset API, `liquers-py`'s
//!   `AssetRef`, `liquers-web`; and every test that builds an environment.
//!
//! # Related concepts
//!
//! - [`store`](crate::store): raw data access by key; the asset manager builds assets over it,
//!   with status, notifications, caching and recomputation from recipes.
//! - [`recipes`](crate::recipes): how a key is computed; an asset is one evaluation of a recipe.
//! - [`State`]: a value with its metadata, which an asset holds once it is ready.
//!
//! # Public API, at a glance
//!
//! An asset is **constructed and managed by an [`AssetManager`]**. Nothing evaluates an
//! `AssetRef` directly: the evaluation body is private to this module, and the run entry points
//! are crate-internal. A caller obtains a handle, then reads from it.
//!
//! | You want to… | Call |
//! |---|---|
//! | Evaluate a query | [`EnvRef::evaluate`](crate::context::EnvRef::evaluate) → [`AssetManager::get_asset`] |
//! | Evaluate a query with a payload | [`EnvRef::evaluate_immediately`](crate::context::EnvRef::evaluate_immediately) → [`AssetManager::apply`] |
//! | Fetch a keyed resource | [`AssetManager::get`] |
//! | Apply a recipe to a state you supply | [`AssetManager::apply`] |
//! | Run your own Rust closure with an asset's [`Context`] | [`AssetManager::closure_asset`] → [`ClosureAsset::run`] |
//! | Wait for a value | [`AssetRef::get`] |
//! | Look without waiting | [`AssetRef::poll_state`], [`AssetRef::status`] |
//! | Describe an asset to a client | [`AssetRef::get_asset_info`] |
//! | Install or remove a keyed value | [`AssetManager::set_state`], [`set_binary`](AssetManager::set_binary), [`remove`](AssetManager::remove) |
//!
//! Everything else here — [`AssetData`], `AssetServiceMessage`, `JobQueue`, `MetadataSaver`, the
//! run entry points — is framework infrastructure.
//!
//! # One evaluation path
//!
//! Every entry point reaches the **same** private evaluation body. Entry points differ only in
//! the asset they construct, never in how it is evaluated, so a behaviour fixed once is fixed for
//! all of them (`CORE-EVALUATE-PATH-CONSOLIDATION`).
//!
//! The body runs in a fixed order, and parts of it are load-bearing:
//!
//! 1. resolve volatility;
//! 2. resolve the recipe — hand off to the key's registered owner, or resolve through the recipe
//!    provider — and apply it, with any payload installed on the context;
//! 3. record observed dependencies in metadata, for **every** entry point;
//! 4. install the value, its type identifier and type name;
//! 5. finalize status — **before** the notification and **before** persistence, so nothing
//!    observes or stores a non-final status;
//! 6. send `ValueProduced`;
//! 7. persist, if this is a keyed asset and this evaluation did not hand off;
//! 8. register with the dependency manager.
//!
//! Two run harnesses wrap that body: a spawning one natively and a spawn-free one for inline
//! managers and wasm. That split is a platform difference, not duplication — collapsing it would
//! mean either giving up the spawned service loop natively or faking a spawn on wasm.
//!
//! # Why the flows differ
//!
//! There is one path, but assets differ along axes that are properties of the asset, not of the
//! code that evaluates it. Each axis is decided when the asset is constructed:
//!
//! | Axis | Why it exists | What it changes |
//! |---|---|---|
//! | **Keyed or not** | whether the asset is associated with a key, and so whether anything can ask for it again | store target, map membership, reuse |
//! | **Initial state supplied** | the caller injects input the identity does not describe | not reproducible: no key, no reuse |
//! | **Payload** | per-call caller context, deliberately *not* part of identity, and it cannot cross a key boundary | never mapped, never reused, never loadable |
//! | **Volatility** | the result is valid but single-use | stored, but written with a status that fast-track refuses |
//! | **Delegation** | another asset owns the key | hand-off: no write, no second dependency edge |
//! | **Fast-track** | a stored value is already valid | evaluation is skipped entirely |
//! | **Queued or inline** | manager policy | scheduling and the status sequence only |
//!
//! The first five are properties of the asset, the sixth is a relationship between two assets, and
//! only the last is policy.
//!
//! # Keyed assets, storing, and persistence
//!
//! **A keyed asset is an asset associated with a key.** Whether it is keyed, and which key, is
//! known when the manager creates it and is recorded on the asset — never re-derived from the
//! recipe afterwards, because provider resolution replaces that recipe mid-evaluation.
//!
//! Three properties follow in one direction only:
//!
//! ```text
//! stored     => keyed        (only a keyed asset is written to the store)
//! persistent => stored       (only a stored asset can be loaded back)
//! ```
//!
//! So **not keyed means never stored and never loadable**. A volatile keyed asset *is* keyed, so
//! it is stored — it is simply not persistent, because its status is one `try_fast_track` refuses.
//! An ad-hoc `apply` asset is not keyed, so the question of whether it may write never arises.
//!
//! Ownership is approximated by keyedness. Whether the manager *registers* a keyed asset in its
//! key map is a separate caching-and-sharing decision that belongs to the manager: declining to
//! register a non-volatile keyed asset still produces correct results, and a volatile keyed asset
//! is deliberately never registered. A non-volatile keyed asset that writes while not the
//! registered owner records a warning in its metadata rather than failing
//! (`ASSET-REGISTRATION-OWNERSHIP-CONTRACT`).
//!
//! ## Where the key comes from, and how to read it back
//!
//! The [`AssetManager`] that creates the asset supplies the answer, because it is the only party
//! that knows which request the asset serves:
//!
//! | Created by | Keyed? |
//! |---|---|
//! | [`AssetManager::get`], or [`AssetManager::get_asset`] on a pure key query | yes, with that key |
//! | [`AssetManager::get_asset`] on any other query | no |
//! | [`AssetManager::apply`] | no — ad hoc, never in a map |
//! | [`AssetManager::closure_asset`] | no — ad hoc, never in a map, never stored |
//!
//! It is then passed to the constructors as `key: Option<Key>`
//! ([`AssetData::new`], [`AssetData::new_ext`]), recorded on the asset, and read back with
//! [`AssetRef::key`]. It is also projected into metadata — [`MetadataRecord::key`](crate::metadata::MetadataRecord::key)
//! and [`AssetInfo::key`](crate::metadata::AssetInfo::key) — so a client can tell a keyed asset
//! from a non-keyed query asset built from the same query, which it could not before.
//!
//! Being keyed is necessary for storing but not sufficient for being *loadable*. Three further
//! properties of the evaluation each break reproducibility, and any one of them means the result
//! must not be handed to a later caller as if it were the recipe's own output: a payload (see
//! [`AssetRef::payload_required`]), a supplied initial state, and volatility. They are the first
//! rows of the table in [Why the flows differ](#why-the-flows-differ).
//!
//! # Evaluation entry points
//!
//! | Entry point | Initial state | Payload | Keyed | Returns |
//! |---|---|---|---|---|
//! | [`AssetManager::get_asset`] / [`AssetManager::get`] | empty | no | for a key | queued: a scheduled handle; inline: after evaluation |
//! | [`AssetManager::apply`] | supplied | optional | no | after evaluation, on both managers |
//! | [`AssetManager::closure_asset`] + [`ClosureAsset::run`] / [`run_inline`](ClosureAsset::run_inline) | empty | optional | no | the handle at once; `run` after the closure |
//!
//! `apply` evaluates before returning and takes no job-queue slot: its asset is in no map, never
//! reused and not keyed, so queueing buys nothing, while taking a slot from inside a command that
//! already holds one is a deadlock shape.
//!
//! A closure asset runs a Rust closure in place of a recipe, through the same harness, so the
//! closure gets the asset's context (status, cancellation, log, dependency recording, nested
//! evaluation). The handle comes first, so the caller can cancel it; `run` consumes it, so the
//! closure runs at most once. Dropping a native `run` is not cancelling it; a dropped `run_inline`
//! ends the asset `Cancelled`.
//!
//! # Typical lifecycle
//!
//! An evaluated asset typically moves through these phases:
//!
//! ```text
//! None or Recipe -> Submitted -> Processing -> Ready
//!                                  |
//!                                  +-> Dependencies -> Processing
//!                                  +-> Error or Cancelled
//! ```
//!
//! `Submitted` is specific to queued execution and may be skipped by an inline
//! manager. `Dependencies` means evaluation is waiting for another asset. A
//! successful volatile evaluation finishes as `Volatile` instead of `Ready`.
//! A `Ready` or `Override` asset may later become `Expired`.
//!
//! `Source`, `Override`, and `Directory` are terminal states created through
//! store, override, or directory operations rather than the usual evaluation
//! sequence. `Partial` is reserved for future support for publishing intermediate
//! results; that functionality is not completely implemented.
//!
//! # Volatility
//!
//! Volatility is similar to an extremely short expiration: a volatile result is
//! not retained for reuse, and another manager request evaluates it again. The
//! important difference is that a freshly produced volatile state is valid and
//! available to the dependent evaluation that requested it. Its terminal status
//! is `Volatile`, not `Expired`.
//!
//! Volatility is contagious. A query, command, recipe, immediate-expiration policy,
//! or volatile dependency can make an evaluation volatile. An asset that depends
//! on volatile input also produces a volatile result, so the result is not reused
//! as a stable cached asset.
//!
//! Most of it is known from the plan, before evaluation. The rest is decided during
//! the run and recorded on the asset, which is the authority: a command calls
//! `Context::set_volatile`, and the context calls it itself when a dependency it
//! resolved is volatile by its metadata — whether the plan named it or the command
//! evaluated it at run time. An ad-hoc asset records its plan's volatility when the
//! plan is applied. Finalization reads the flag, so such an asset finishes
//! `Volatile`, and a map entry made for it before is evicted on the next request
//! (`specs/design/runtime-volatility/`).
//!
//! # Identity, reuse, and fast-track loading
//!
//! A pure key query is resolved through the key-asset map. Other queries use the
//! query-asset map. Non-volatile entries may be reused by later manager requests.
//! Volatile requests create a new asset instead of using those maps. Assets created
//! by [`AssetManager::apply`] are ad hoc and are not inserted into either map; being
//! non-keyed, they are never written to the store either.
//!
//! Before evaluating a keyed resource with no supplied initial state, a manager
//! attempts a fast-track load from the store. Stored `Ready`, `Source`, and
//! `Override` values are accepted if deserialization succeeds and recorded
//! dependency versions are not stale. Other statuses, corrupt data, or stale
//! dependencies cause normal evaluation instead. Non-key queries and apply
//! operations are not fast-tracked.
//!
//! # Status and reads
//!
//! [`Status`] describes lifecycle state. Typical queued
//! evaluation passes through `None`, `Submitted`, and `Processing`; it may use
//! `Dependencies` while awaiting another asset and ends in `Ready`, `Volatile`,
//! `Error`, or `Cancelled`. `Source`, `Override`, `Directory`, and `Expired` are
//! also terminal according to [`Status::is_finished`](crate::metadata::Status::is_finished).
//! The status type classifies states; `AssetData::set_status` does not enforce a
//! transition graph.
//!
//! Read methods have deliberately different contracts:
//!
//! | Method | Waits | Expired value | Lock behavior |
//! |---|---:|---:|---|
//! | [`AssetRef::get`] | Yes | Returns an error if expiry is observed while waiting | Async read lock |
//! | [`AssetRef::poll_state`] | No | Hidden | Async read lock |
//! | [`AssetRef::poll_state_any_status`] / [`AssetRef::get_any_status`] | No | Returned when retained | Async read lock |
//! | [`AssetRef::try_poll_state`] | No | Hidden | Returns `None` if the lock is unavailable |
//! | [`AssetRef::get_binary`] | May wait and serialize | Returns an error | Async locks |
//! | [`AssetRef::poll_binary`] | No | Hidden | Async read lock |
//! | [`AssetRef::poll_binary_any_status`] | No | Returned when cached | Async read lock |
//! | [`AssetRef::get_binary_any_status`] | No, but may serialize | Returned, serializing if needed | Async locks |
//! | [`AssetRef::try_poll_binary`] | No | Hidden | Returns `None` if the lock is unavailable |
//!
//! Both families derive from one classifier, `Status::read_exposure()`, so they cannot drift
//! apart: `Value` (`Ready`, `Source`, `Override`, `Volatile`), `MetadataOnly` (`Directory`,
//! `Error`, `Cancelled`), `Expired`, and `Pending` (everything else, including `Partial`).
//!
//! `poll_state` returns an actual value for `Value`, a no-value state carrying metadata for
//! `MetadataOnly`, and `None` for `Expired` and `Pending`. Intermediate reads for `Partial` are
//! not yet supported.
//!
//! The binary family renders the same classification in its own terms. `MetadataOnly` has no
//! binary counterpart — a metadata-only *value* exists, a metadata-only *byte string* does not —
//! so binary reads report absence: `None` where the signature allows it, `Err` from `get_binary`.
//! `Err` carries the asset's own recorded failure for `Error`, and a constructed one for
//! `Cancelled` and `Directory`, which record none.
//!
//! `Expired` is a cache miss for every normal read of either family, including when serialized
//! bytes are still cached. Retained data is reachable only by explicit opt-in: the `*_any_status`
//! reads, or `to_override` to accept it. This applies uniformly, including to an asset labelled
//! `Expired` by `finish_run_with_result` because its evaluation consumed a stale dependency —
//! such a result is fresh but uncacheable, and whether it is acceptable is the caller's judgement
//! to make explicitly.
//! Consequently, a finalized evaluation failure observed through an existing
//! `AssetRef::get` can be represented by `Ok(State)` whose metadata contains the
//! error, rather than by `Err`.
//!
//! # Notifications
//!
//! [`AssetNotificationMessage`] is delivered through a Tokio [`watch`] channel. A
//! watch receiver retains only the latest
//! notification; intermediate notifications may be coalesced or overwritten.
//! Notifications are wake-up hints, not an event log. After waking, read
//! [`AssetRef::status`], [`AssetRef::get_metadata`], or one of the polling methods
//! for authoritative state. Subscribe before checking state when implementing a
//! wait loop, and check state again before awaiting `changed()` to avoid a lost
//! wake-up race.
//!
//! [`AssetServiceMessage`] uses an internal unbounded MPSC channel for reliable
//! control, logs, and progress updates. Although its type is public, application
//! code should not use it as a general asset mutation API.
//!
//! # Persistence
//!
//! Normal evaluation uses `evaluate_and_store`: after producing a value it updates
//! the asset, attempts persistence when the recipe supplies a key or `store_to`
//! key, and records a [`PersistenceStatus`]. With the queued manager, persistence
//! is normally started in the background, so a ready value can be observable
//! before the store write finishes. Immediate-manager evaluation persists
//! synchronously because it does not spawn background work. A serialization failure
//! is recorded as `NonSerializable`; other persistence failures are
//! `NotPersisted`. Persistence failure does not replace a successfully calculated
//! in-memory value with an evaluation error.
//!
//! [`AssetManager::set_binary`] writes directly to the store and removes an
//! existing in-memory entry. [`AssetManager::set_state`] creates an in-memory
//! entry and writes the value or, for non-serializable data, its metadata. External
//! data becomes `Source` when no recipe exists and `Override` when a recipe exists,
//! except that caller-supplied `Expired` and `Error` statuses are preserved.
//!
//! # Expiration, recovery, and removal
//!
//! Normal manager requests treat cached `Expired`, `Error`, and `Cancelled`
//! entries as misses and create a fresh asset. An existing expired handle does not
//! silently recompute; request the key or query from the manager again.
//!
//! `DefaultAssetManager` tracks finite expiration deadlines in a background
//! monitor. [`ImmediateAssetManager`] has no monitor and checks ready assets lazily
//! when they are requested. [`AssetManager::get_any_status`] is a keyed,
//! no-evaluation recovery read that can return retained expired data.
//! [`AssetManager::to_override`] promotes retained keyed data to `Override`.
//! [`AssetManager::remove`] removes the in-memory key entry, dependency record, and
//! stored value, but does not remove its recipe; a later request can therefore
//! evaluate a recipe-backed asset again.
//!
//! [`AssetRef::cancel`] is best-effort. It acts only on submitted, dependency,
//! processing, or partial assets. A submitted asset ends `Cancelled` at once; for a
//! running one it is a request, which the run honours at its next suspension point
//! (or a command honours through `Context::is_cancelled`). A run whose command has
//! already returned `Ok` ends ready and is stored. A cancellation reaching a dependent
//! cascades: the dependent ends `Cancelled` too, with the same cause, whose `query`
//! names the asset that was cancelled. On native targets `cancel` waits at most five
//! seconds for the run to finish and returns `Ok(())` on timeout. Replacing an asset
//! (`set`, `set_state`, `remove`, `to_override`) uses
//! [`AssetRef::cancel_for_replacement`], which discards the run's late result.
//!
//! A run that goes stale is superseded: when new content reaches something a running keyed asset
//! has read (its own recipe's version, or a dependency it waited for), the manager unmaps it at
//! once, so the next request starts a current run. A run younger than
//! [`AssetManager::stale_run_cancel_window`] is cancelled; an older one is detached
//! ([`AssetManager::detached_runs`]) and finishes `Expired` without writing, until the key's next
//! valid result cancels it. A key never has more than two runs. Deadlines, explicit expiries,
//! audits and removals keep the stale-dependency route for a running dependent instead
//! (`specs/reference/ASSETS.md` §A run that goes stale).
//!
//! # Manager implementations
//!
//! `DefaultAssetManager` and `JobQueue` are available only on non-Wasm targets
//! and require a Tokio runtime when constructed because they spawn background
//! tasks. [`ImmediateAssetManager`] is spawn-free and timer-free, runs evaluation
//! in the caller's task, and is the manager used for browser-compatible execution.
//!
//! # Examples
//!
//! A closure run as an ad-hoc asset, then the asset read back:
//!
//! ```
//! # use liquers_core::{assets::AssetManager, context::{Environment, SimpleEnvironment}};
//! # use liquers_core::value::{Value, ValueInterface};
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let envref = SimpleEnvironment::<Value>::new().to_ref();
//! let closure = envref.get_asset_manager().closure_asset("example")?;
//! let asset = closure.asset().clone();
//! let answer = closure.run(|_context| async { Ok((Value::from("x"), 42)) }, None).await?;
//! assert_eq!(answer, Some(42));
//! assert_eq!(asset.get().await?.try_into_string()?, "x");
//! # Ok(()) }
//! ```
//!
//! Longer examples: `liquers-core/tests/closure_asset.rs` (closure assets),
//! `liquers-core/tests/asset_cancellation.rs` (cancellation), `liquers-core/tests/apply_ad_hoc.rs`
//! (ad-hoc recipes); more in `liquers-core/tests/`.
//!

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Weak},
};
// Used only by the native-only manager and job queue.
#[cfg(not(target_arch = "wasm32"))]
use std::{collections::VecDeque, sync::atomic::AtomicUsize};

use async_trait::async_trait;
#[cfg(not(target_arch = "wasm32"))]
use scc;
#[cfg(not(target_arch = "wasm32"))]
use tokio::sync::Notify;
use tokio::sync::{mpsc, watch, Mutex, RwLock};

use crate::cache_strategy::CacheStrategy;
use crate::command_metadata::PayloadRequirement;
use crate::expiration::ExpirationTime;
use crate::evaluation_session::{EvaluationSession, EvaluationSessionRef};
use crate::interpreter::IsVolatile;

// psm-task join error: a real `JoinError` on native (spawned task), but the inline path never
// spawns, so on wasm there is no join error type — `Infallible` stands in (that `Err` arm is
// unreachable there).
#[cfg(not(target_arch = "wasm32"))]
type PsmJoinError = tokio::task::JoinError;
#[cfg(target_arch = "wasm32")]
type PsmJoinError = std::convert::Infallible;
use crate::metadata::{
    AssetInfo, DependencyKey, DependencyRecord, ExpiryCause, ExpiryReason, LogEntry,
    MetadataRecord, ProgressEntry, ReadExposure, Version, VersionCheck, VersionKind,
};
use crate::environment_builder::{DependencyAuditPolicy, VersionVerification};
use crate::value::ValueInterface;
use crate::{context::Context, metadata::LogEntryKind};
use crate::{
    context::{EnvRef, Environment},
    error::{Error, ErrorCategory, ErrorType},
    metadata::{Metadata, Status},
    query::{Key, Query},
    recipes::{AsyncRecipeProvider, Recipe},
    state::State,
    value::DefaultValueSerializer,
};

/// The error an asset or a manager reports when it outlives its environment.
///
/// Managers and assets hold the environment weakly
/// (`specs/design/environment-manager-reference-cycle/`), so dropping the last [`EnvRef`] drops
/// the environment even while an `Arc` of its manager, or an [`AssetRef`], is still held.
fn environment_dropped() -> Error {
    Error::general_error(
        "the environment was dropped; this asset or asset manager outlived it".to_string(),
    )
}

/// Upgrades a weak back-reference to the environment, or reports [`environment_dropped`].
fn upgrade_envref<E: Environment>(env: &Weak<E>) -> Result<EnvRef<E>, Error> {
    env.upgrade().map(EnvRef).ok_or_else(environment_dropped)
}

/// Upgrades a weak back-reference to the environment for an infallible accessor.
///
/// # Panics
///
/// When the environment was dropped (teardown). Code that can fail uses a `try_get_envref`
/// accessor instead.
fn expect_envref<E: Environment>(env: &Weak<E>) -> EnvRef<E> {
    match env.upgrade() {
        Some(env) => EnvRef(env),
        None => panic!(
            "the environment was dropped (teardown) while an asset or asset manager still used it; \
             use try_get_envref where this can happen"
        ),
    }
}

/// A reliable message sent to an asset's internal service loop.
///
/// The service channel is an unbounded MPSC channel used by the scheduler and
/// [`Context`] for lifecycle control, logs, and progress. Application consumers
/// should normally observe [`AssetNotificationMessage`] and read authoritative
/// state through [`AssetRef`] instead of sending these messages.
#[derive(Debug, Clone)]
pub enum AssetServiceMessage {
    /// Job has been submitted to the queue
    JobSubmitted,
    /// Job has started execution
    JobStarted,
    /// Log message has been emitted
    LogMessage(LogEntry),
    /// Primary progress has been updated
    UpdatePrimaryProgress(ProgressEntry),
    /// Secondary progress has been updated
    UpdateSecondaryProgress(ProgressEntry),
    /// Job is requested to be cancelled
    Cancel,
    /// An error occurred; the job will finish.
    ErrorOccurred(Error),
    /// The job is about to finish; only housekeeping remains.
    JobFinishing,
    /// Job is finished, no further action will be taken
    JobFinished,
}

/// A best-effort notification that an asset may have changed.
///
/// Notifications use a [`tokio::sync::watch`] channel, so receivers see the latest
/// value and may miss intermediate messages. Treat a notification as a reason to
/// inspect [`AssetRef`] state, not as an auditable event stream.
#[derive(Debug, Clone)]
pub enum AssetNotificationMessage {
    Initial,
    JobSubmitted,
    JobStarted,
    StatusChanged(Status),
    ValueProduced,
    ErrorOccurred(Error),
    LogMessage,
    PrimaryProgressUpdated(ProgressEntry),
    SecondaryProgressUpdated(ProgressEntry),
    JobFinished,
    Expired,
    /// The asset was removed from the manager (by `remove`, or replaced by `set_binary` /
    /// `set_state`) after being cancelled. Terminal for anyone holding this asset: request the key
    /// again for a fresh one.
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Outcome of the most recent value-persistence path for an asset.
///
/// This is separate from [`Status`]: evaluation can succeed and expose a value
/// while persistence is `NonSerializable` or `NotPersisted`.
pub enum PersistenceStatus {
    /// No persistence attempt has been made yet, or the most recent attempt was skipped (the
    /// asset was cancelled, or its metadata says `stored: false`). Never "written".
    None,
    /// Value and metadata have been persisted.
    Persisted,
    /// Value cannot be serialized in current representation.
    NonSerializable,
    /// Persistence was attempted but failed.
    NotPersisted,
}

/// What `AssetRef::save_to_store` did, when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveOutcome {
    /// `store.set` completed.
    Written,
    /// Nothing was written: the asset was cancelled (before or after serialization), or its
    /// metadata says `stored: false`. Recorded as `PersistenceStatus::None`, never `Persisted`.
    Skipped,
}

/// Internal-style coalescing helper for persisting asset metadata updates.
///
/// On native targets it limits background writes to the configured interval. On
/// Wasm it writes the latest pending metadata inline because no timer task is used.
pub struct MetadataSaver {
    state: Mutex<MetadataSaverState>,
    /// Read only by the native debounce (`save_task`); on wasm32 the saver writes inline.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    interval: std::time::Duration,
    /// Set once the asset was replaced: its key's store entry belongs to the replacement, so
    /// nothing more is written for it (see [`Self::close`]).
    closed: AtomicBool,
    /// Held across the asset's value write (`save_to_store`), so [`Self::close`] can wait for a
    /// write already under way and a later one sees `closed`.
    value_write: Mutex<()>,
}

#[derive(Default)]
struct MetadataSaverState {
    pending: Option<Metadata>,
    #[cfg(not(target_arch = "wasm32"))]
    last_save: Option<std::time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    in_flight: Option<tokio::task::JoinHandle<()>>,
}

impl MetadataSaver {
    /// Constructs and initializes a new runtime object for asset processing.
    ///
    /// Arguments:
    /// - `interval`: Minimum interval between metadata save attempts.
    pub fn new(interval: std::time::Duration) -> Self {
        Self {
            state: Mutex::new(MetadataSaverState::default()),
            interval,
            closed: AtomicBool::new(false),
            value_write: Mutex::new(()),
        }
    }

    /// Stop writing: drop the pending metadata, wait for a write already under way — a metadata
    /// save or the asset's value write — and ignore every later save. Used when the asset is
    /// replaced, so that none of it — its value, a status, a log line from its still-running
    /// command — lands on top of the replacement's.
    pub(crate) async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        #[cfg(not(target_arch = "wasm32"))]
        let in_flight = {
            let mut lock = self.state.lock().await;
            lock.pending = None;
            lock.in_flight.take()
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = in_flight {
            let _ = handle.await;
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.state.lock().await.pending = None;
        }
        // A value write holding the gate finishes first; one that takes it later sees `closed`.
        drop(self.value_write.lock().await);
    }

    /// Supersede the pending metadata, then take the value-write gate, held across the store
    /// write of the asset's value and metadata. `None` when the saver is closed: the asset was
    /// replaced, and its key's entry belongs to the replacement.
    pub(crate) async fn begin_value_write(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.supersede().await;
        let guard = self.value_write.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        Some(guard)
    }

    /// Drop the pending metadata and wait for a write already under way, without closing the
    /// saver. Called just before the asset's value and final metadata are written together, so
    /// that a snapshot queued during the run (status `Processing`) cannot land on top of them.
    pub(crate) async fn supersede(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        let in_flight = {
            let mut lock = self.state.lock().await;
            lock.pending = None;
            lock.in_flight.take()
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = in_flight {
            let _ = handle.await;
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.state.lock().await.pending = None;
        }
    }

    /// Enqueue metadata for persistence and trigger a single coalescing worker task.
    pub async fn save_immediately<E: Environment>(
        self: &Arc<Self>,
        metadata: Metadata,
        key: Option<Key>,
        envref: EnvRef<E>,
    ) {
        let mut lock = self.state.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        lock.pending = Some(metadata);

        #[cfg(not(target_arch = "wasm32"))]
        {
            match envref.get_asset_manager().eval_mode() {
                // The inline manager runs in the caller's task, which may have no tokio runtime
                // (`futures::executor::block_on`), so it cannot spawn the coalescing worker.
                EvalMode::Inline => {
                    Self::persist_inline(lock, key, envref).await;
                }
                EvalMode::Queued => {
                    if let Some(handle) = lock.in_flight.as_ref() {
                        if !handle.is_finished() {
                            return;
                        }
                        lock.in_flight = None;
                    }
                    let saver = self.clone();
                    // The store only: a coalescing save may wait out the interval, and must not
                    // keep the environment alive meanwhile.
                    let store = envref.get_async_store();
                    lock.in_flight = Some(tokio::spawn(async move {
                        saver.save_task(key, store).await;
                    }));
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::persist_inline(lock, key, envref).await;
        }
    }

    /// Inline persist of the pending metadata: no spawn, no debounce, no `std::time::Instant`
    /// (which panics on wasm32-unknown-unknown). Used on wasm and by the inline manager.
    async fn persist_inline<E: Environment>(
        mut lock: tokio::sync::MutexGuard<'_, MetadataSaverState>,
        key: Option<Key>,
        envref: EnvRef<E>,
    ) {
        let payload = lock.pending.take();
        drop(lock);
        // `stored: false` — no store write at all, not even a metadata-only entry: leaving
        // one behind is exactly the corrupted-data-on-reload trap
        // (METADATA-ONLY-ENTRY-RELOADS-AS-CORRUPTED).
        if let (Some(metadata), Some(key)) = (payload, key.as_ref()) {
            if metadata.stored() {
                let _ = envref.get_async_store().set_metadata(key, &metadata).await;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    async fn save_task(self: Arc<Self>, key: Option<Key>, store: Arc<dyn crate::store::AsyncStore>) {
        loop {
            let maybe_payload = {
                let mut lock = self.state.lock().await;
                let Some(_pending) = lock.pending.as_ref() else {
                    lock.in_flight = None;
                    return;
                };

                if let Some(last_save) = lock.last_save {
                    let elapsed = std::time::Instant::now().duration_since(last_save);
                    if elapsed < self.interval {
                        let wait = self.interval - elapsed;
                        drop(lock);
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                }

                lock.pending.take()
            };

            if self.closed.load(Ordering::SeqCst) {
                return;
            }
            if let Some(metadata) = maybe_payload {
                if let Some(key) = key.as_ref() {
                    // `stored: false` — this is the easiest-to-miss, most frequent writer for a
                    // non-stored key: the service loop calls it on every status, log and progress
                    // change. Skip the write entirely, no metadata-only entry either
                    // (METADATA-ONLY-ENTRY-RELOADS-AS-CORRUPTED).
                    if !metadata.stored() {
                        continue;
                    }
                    if let Err(error) = store.set_metadata(key, &metadata).await {
                        eprintln!("Metadata save failed for key {}: {}", key, error);
                    } else {
                        let mut lock = self.state.lock().await;
                        lock.last_save = Some(std::time::Instant::now());
                    }
                }
            }
        }
    }
}

/// A request to cancel one asset's run, shared by the asset and every [`Context`] of that run.
///
/// Readable from synchronous code without a lock, so a command can poll it
/// (`Context::is_cancelled`). The run races its evaluation against [`Self::requested`] and is the
/// only party that turns a request into a status: a request alone never finalizes anything.
/// Never held across an await.
pub(crate) struct CancellationRequest {
    requested: AtomicBool,
    /// Written before `requested` is set (Release), read after it is seen (Acquire).
    cause: std::sync::Mutex<Option<Error>>,
    notify: tokio::sync::Notify,
    /// Set when a command returned `Ok` and no later step that can suspend has begun: the run
    /// has passed its point of no return, so a request no longer drops it. A gate, not a drop:
    /// the request stays pending and applies again once [`Self::reopen`] is called.
    committed: AtomicBool,
}

impl CancellationRequest {
    pub(crate) fn new() -> Self {
        CancellationRequest {
            requested: AtomicBool::new(false),
            cause: std::sync::Mutex::new(None),
            notify: tokio::sync::Notify::new(),
            committed: AtomicBool::new(false),
        }
    }

    /// A command returned `Ok`: until [`Self::reopen`], a request does not drop the run.
    pub(crate) fn commit(&self) {
        self.committed.store(true, Ordering::Release);
    }

    /// A step that can suspend begins (or a run starts): a request applies again, including one
    /// made while the run was committed.
    pub(crate) fn reopen(&self) {
        if self.committed.swap(false, Ordering::AcqRel) && self.is_requested() {
            self.notify.notify_waiters();
        }
    }

    fn is_committed(&self) -> bool {
        self.committed.load(Ordering::Acquire)
    }

    /// Request cancellation with `cause`. The first cause wins; returns whether this call made
    /// the request.
    pub(crate) fn request(&self, cause: Error) -> bool {
        {
            let mut guard = self.cause.lock().unwrap_or_else(|e| e.into_inner());
            if self.requested.load(Ordering::Acquire) {
                return false;
            }
            *guard = Some(cause);
            self.requested.store(true, Ordering::Release);
        }
        self.notify.notify_waiters();
        true
    }

    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    /// The cause of a pending request, if there is one.
    pub(crate) fn cause(&self) -> Option<Error> {
        if !self.is_requested() {
            return None;
        }
        self.cause.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Forget a request that a successful run overtook (D6).
    pub(crate) fn clear(&self) {
        let mut guard = self.cause.lock().unwrap_or_else(|e| e.into_inner());
        self.requested.store(false, Ordering::Release);
        self.committed.store(false, Ordering::Release);
        *guard = None;
    }

    /// Completes once cancellation has been requested while the run is not committed.
    pub(crate) async fn requested(&self) {
        loop {
            let mut notified = std::pin::pin!(self.notify.notified());
            // Registered before the check, so a request (or a reopen) made in between is not
            // lost.
            notified.as_mut().enable();
            if self.is_requested() && !self.is_committed() {
                return;
            }
            notified.await;
        }
    }
}

impl std::fmt::Debug for CancellationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationRequest")
            .field("requested", &self.is_requested())
            .finish()
    }
}

/// What the stale-run policy reads about a dependent the cascade reached
/// ([`AssetRef::stale_run_facts`]).
pub(crate) struct StaleRunFacts {
    status: Status,
    /// The current run consumed the dependency the cascade came through.
    consumed: bool,
    started: Option<chrono::DateTime<chrono::Utc>>,
}

/// Whether `status` belongs to an evaluation that has not reached its terminal status yet.
/// Every terminal transition of a run (ready, failed, cancelled) happens from one of these, once.
fn is_in_flight(status: Status) -> bool {
    match status {
        Status::None
        | Status::Recipe
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial => true,
        Status::Directory
        | Status::Error
        | Status::Storing
        | Status::Ready
        | Status::Expired
        | Status::Cancelled
        | Status::Source
        | Status::Override
        | Status::Volatile => false,
    }
}

/// The detached runs of a manager's keys: at most one per key.
///
/// A detached run is a keyed run that went stale while it ran and had been running for at least
/// the manager's cancel time window ([`AssetManager::stale_run_cancel_window`]). It was unmapped
/// from its key and keeps running, but finishes `Expired`, writing and registering nothing; the
/// key's next valid result cancels it (`specs/design/cancel-superseded-evaluations/`). Keeping it
/// here is what bounds a key to two runs at a time: one detached, one current.
///
/// Locked only for a brief synchronous insert, lookup or removal, never across an `.await`.
pub struct DetachedRuns<E: Environment> {
    runs: std::sync::Mutex<HashMap<Key, AssetRef<E>>>,
}

impl<E: Environment> Default for DetachedRuns<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Environment> DetachedRuns<E> {
    /// An empty set.
    pub fn new() -> Self {
        DetachedRuns {
            runs: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The map, recovering it from a poisoned lock: every operation on it is a single map call,
    /// so a panic elsewhere cannot have left it half-updated.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, AssetRef<E>>> {
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `key` has a detached run.
    pub fn has(&self, key: &Key) -> bool {
        self.lock().contains_key(key)
    }

    /// Record `run` as `key`'s detached run, unless `key` already has one: `false` then.
    pub fn try_insert(&self, key: &Key, run: AssetRef<E>) -> bool {
        let mut runs = self.lock();
        if runs.contains_key(key) {
            return false;
        }
        runs.insert(key.clone(), run);
        true
    }

    /// Remove and return `key`'s detached run.
    pub fn take(&self, key: &Key) -> Option<AssetRef<E>> {
        self.lock().remove(key)
    }

    /// Remove `key`'s detached run only if it is the asset `asset_id` (a detached run that
    /// finished). Returns whether it removed it.
    pub fn remove_if(&self, key: &Key, asset_id: u64) -> bool {
        let mut runs = self.lock();
        match runs.get(key) {
            Some(run) if run.id() == asset_id => {
                runs.remove(key);
                true
            }
            Some(_) | None => false,
        }
    }

    /// Every detached run, for a shutdown that cancels or waits for them.
    pub fn all(&self) -> Vec<AssetRef<E>> {
        self.lock().values().cloned().collect()
    }
}

/// Mutable runtime record behind an [`AssetRef`].
///
/// This stores the recipe, optional input and output representations, metadata,
/// lifecycle status, persistence state, and communication channels. Applications
/// normally use [`AssetRef`] or [`AssetManager`] rather than construct or mutate
/// this type directly.
pub struct AssetData<E: Environment> {
    id: u64,
    /// Recipe associated with this runtime asset.
    pub recipe: Recipe,

    /// Weak, so a cached asset does not own its environment. Work in progress pins the
    /// environment through its run claim or job-queue entry instead.
    envref: Weak<E>,
    // Service channel (mpsc) for control messages
    service_tx: mpsc::UnboundedSender<AssetServiceMessage>,
    service_rx: Arc<Mutex<mpsc::UnboundedReceiver<AssetServiceMessage>>>,

    // Notification channel (watch) for client notifications
    notification_tx: watch::Sender<AssetNotificationMessage>,
    _notification_rx: watch::Receiver<AssetNotificationMessage>,

    initial_state: State<E::Value>,

    query: Arc<Option<Query>>,

    /// This is used to store the data in the asset if available.
    data: Option<Arc<E::Value>>,

    /// This is used to store the binary representation of the data in the asset if available.
    /// If both data and binary is available, they will represent the same data and can be used interchangeably.
    binary: Option<Arc<Vec<u8>>>,

    /// Metadata
    pub(crate) metadata: Metadata,
    metadata_saver: Arc<MetadataSaver>,

    /// Current status
    status: Status,

    /// If true, the asset will be saved to the store in the background.
    /// By default true.
    /// This may not be ideal for some use cases, e.g. when the binary representation needs
    /// to be created in python
    pub(crate) save_in_background: bool,

    /// True once the run's progress has been finalized ([`AssetRef::finalize_primary_progress`]).
    /// Until then the service loop applies progress updates even after the status became
    /// finished, because finalization runs after the loop has drained and normalizes them; after
    /// it, late progress updates are dropped (post-finish message policy).
    progress_finalized: bool,

    /// Cancellation request of the current run, shared with every `Context` of that run.
    /// A request is not a status: the run decides the terminal status (see `AssetRef::cancel`).
    cancellation: Arc<CancellationRequest>,

    /// The key this asset is associated with — it is a *keyed asset* — or `None` when it is not.
    ///
    /// Set at construction by whoever creates the asset, which knows the answer because the key is
    /// the argument it was called with. Never re-derived from the recipe afterwards: provider
    /// resolution replaces the recipe mid-evaluation, which is why re-derivation produced
    /// divergent answers (`CORE-EVALUATE-PATH-CONSOLIDATION`).
    ///
    /// Only a keyed asset may be written to the store, and only a stored asset can be loadable.
    /// Registration in the manager's key map is a separate, manager-owned question about caching
    /// and sharing — see `ASSET-REGISTRATION-OWNERSHIP-CONTRACT`.
    key: Option<Key>,

    /// If true, this asset is volatile (computed from recipe/plan before execution)
    is_volatile: bool,

    /// Chain of payload-evaluated queries leading to this asset, used for cycle detection.
    ///
    /// A payload-evaluated asset is not a dependency-graph node, so the graph cannot detect a
    /// cycle among such assets. The path is carried here rather than on `Context` because each
    /// nested asset builds a fresh context; propagating through `AssetData` is how volatility
    /// already crosses that boundary.
    payload_path: Vec<Query>,

    /// Resolved expiration time for this asset
    expiration_time: ExpirationTime,

    /// Tracks persistence lifecycle for value-producing paths.
    persistence_status: PersistenceStatus,
    /// Last persistence error, when relevant.
    last_persistence_error: Option<Error>,

    /// Set when this asset consumed a dependency whose value had expired mid-execution: the
    /// **first** such dependency, by key (or by query when it has no key); later ones only add
    /// log entries. The stale value is used (no mid-run recompute), but at completion the asset
    /// is labeled `Expired` — with `Direct { StaleDependency { dependency } }` as its reason — so
    /// the next access recomputes it. See `wait_for_dependency`.
    stale_dependency: Option<DependencyKey>,

    /// When the current run started: set on the first move into `Dependencies` or `Processing`,
    /// cleared by a move back to `Recipe` or `Submitted`. The stale-run policy compares it with the
    /// manager's cancel time window. `chrono`, because `std::time::Instant` panics on wasm32.
    run_started: Option<chrono::DateTime<chrono::Utc>>,
    /// What the current run has consumed: its own recipe (`-R-recipe/<key>`) and every
    /// dependency it waited for. A change reaches a running asset through the dependency graph,
    /// whose edges may be left over from an earlier run; only a change to something in this list
    /// supersedes the run.
    consumed: Vec<DependencyRecord>,
    /// The version of its own recipe the current run read, for a keyed run. A recipe change is
    /// compared with it directly: the run's edge to its recipe enters the dependency graph only
    /// when the run completes, so the cascade cannot reach a running asset through it.
    consumed_recipe_version: Option<Version>,
    /// Set when the manager detached this run: it was superseded after running for at least the
    /// cancel time window. It runs on, but finishes `Expired` and writes and registers nothing.
    detached: bool,

    /// The key's resolved recipe declared a non-empty title, which is then final: a command's
    /// `Context::set_title` does not replace it. See `design/context-title-description/`.
    recipe_sets_title: bool,
    /// The same for the description.
    recipe_sets_description: bool,
    /// Set by a dropped [`InlineRunClaim`] that could not take the lock to repair the status it
    /// left behind: the `Processing` / `Dependencies` status then has no live runner, and the
    /// next inline claim takes the run over instead of waiting for it. Cleared by every claim.
    inline_run_abandoned: Arc<AtomicBool>,
    /// Set by [`AssetManager::closure_asset`]: the asset runs a closure, which a run consumes. A
    /// dropped inline run then ends `Cancelled` instead of being repaired to `Recipe`, because
    /// the placeholder recipe is not what the asset was for and nobody could run the closure
    /// again.
    runs_closure: bool,

    /// An outside change [`Self::try_fast_track`] found in the stored bytes, waiting to be applied
    /// with [`AssetManager::apply_external_change`].
    ///
    /// It cannot be applied where it is found: `try_fast_track` runs under this asset's `data`
    /// write lock, and applying takes `key_mutation_lock`, which every keyed mutation takes
    /// *before* asset locks. [`AssetRef::fast_track`] takes it after dropping the lock.
    pending_external_change: Option<PendingExternalChange>,

    /// Why the last [`Self::try_fast_track`] declined the stored value, when it knows: the answer
    /// [`AssetRef::evaluate_recipe_outcome`] gives when no recipe makes the key either. `None`
    /// after a decline means the key holds no value (`AssetNotFound`).
    fast_track_refusal: Option<FastTrackRefusal>,

    /// The evaluation session this asset was scheduled into, or that its run began
    /// (`crate::evaluation_session`). Weak: a session pins its assets, so a strong reference here
    /// would be a cycle. Running `Context`s hold the session strongly.
    evaluation_session: std::sync::Weak<EvaluationSession<E>>,

    _marker: std::marker::PhantomData<E>,
}

/// Deserialize a stored value from its binary representation, given its recorded type
/// Splits a data format into its base and optional refinement: `csv:comma` -> `("csv", ..)`.
///
/// A refinement narrows a format without changing which parser reads it, so a filename extension
/// of `csv` is *consistent* with a data format of `csv:comma`. Comparing the whole string, as this
/// check did before it was hoisted, warned on every legitimate refinement.
fn data_format_base(data_format: &str) -> &str {
    match data_format.split_once(':') {
        Some((base, _refinement)) => base,
        None => data_format,
    }
}

/// The soft-tier consistency warnings.
///
/// Computed from already-resolved values so that the `MetadataRecord` and `Metadata` entry points
/// cannot produce different diagnostics. Before this was hoisted the same logic existed in four
/// nested copies across `set_binary`/`set_state` on both managers, which is how they drifted.
///
/// See `specs/design/value-type-system/phase2-architecture.md`, "Where the invariants are
/// enforced".
fn soft_consistency_entries(
    effective_data_format: &str,
    extension: Option<&str>,
    media_type: &str,
    expected_media_type: &str,
) -> Vec<LogEntry> {
    let mut entries = Vec::new();
    if let Some(extension) = extension {
        if extension != data_format_base(effective_data_format) {
            entries.push(LogEntry::warning(format!(
                "Filename extension '{extension}' differs from data_format '{effective_data_format}'"
            )));
        }
    }
    if !media_type.trim().is_empty() && media_type != expected_media_type {
        entries.push(LogEntry::warning(format!(
            "media_type '{}' differs from expected '{}' for data_format '{}'",
            media_type, expected_media_type, effective_data_format
        )));
    }
    entries
}

/// The hard-tier required-field check, shared by both entry points.
fn validate_required_fields(
    key: &Key,
    type_identifier: &str,
    type_name: &str,
) -> Result<(), Error> {
    if type_identifier.trim().is_empty() {
        return Err(
            Error::general_error("Metadata type_identifier must not be empty".to_string())
                .with_key(key),
        );
    }
    if type_name.trim().is_empty() {
        return Err(
            Error::general_error("Metadata type_name must not be empty".to_string()).with_key(key),
        );
    }
    Ok(())
}

/// Whether a media-type override is well formed enough to reach an HTTP header.
///
/// A media type is user-controllable by design — it is how a caller shapes a web response — so the
/// guard is on the *shape* of the string rather than on who may set it. CR and LF are what turn
/// that freedom into header injection.
fn validate_media_type_override(key: &Key, media_type: &str) -> Result<(), Error> {
    if media_type.contains('\r') || media_type.contains('\n') {
        return Err(Error::general_error(format!(
            "Media type override must not contain a line break: {media_type:?}"
        ))
        .with_key(key));
    }
    let mut parts = media_type.splitn(2, '/');
    let ok = matches!((parts.next(), parts.next()), (Some(t), Some(sub)) if !t.trim().is_empty() && !sub.trim().is_empty());
    if !ok {
        return Err(Error::general_error(format!(
            "Media type override must have the form type/subtype: {media_type:?}"
        ))
        .with_key(key));
    }
    Ok(())
}

/// Re-types metadata whose value has just been cleared.
///
/// A failed asset holds no value, and the type axis describes **what is available, not what was
/// intended** — so the identifier becomes the none type's, exactly as for any other state holding
/// none. There is no `error` type to switch to: an error is a metadata property (`is_error`,
/// `Status::Error`, `error_data`), never a type a value can have.
///
/// What the asset was *going to* produce is not lost: the query, the key and the filename all
/// survive in the same metadata.
fn retype_as_none<E: Environment>(metadata: &mut Metadata) {
    let none = E::Value::none();
    let _ = metadata.with_type_identifier(none.identifier().to_string());
    let _ = metadata.with_type_name(none.type_name().to_string());
}

/// The hard tier: the invariants whose violation makes a stored value unreadable.
///
/// The **format** check is skipped for an error state. An errored asset often retains the intended
/// output's filename — `report.csv` — while its value is gone and its type has become the none
/// type, so the declared format describes something that is no longer there. Its bytes are not a
/// serialization of the declared type in any case. The *identifier* check still applies, and the
/// none type is registered like any other, so it passes.
///
/// See `specs/design/value-type-system/phase2-architecture.md`, "Where the invariants are
/// enforced".
fn validate_metadata_hard(
    key: &Key,
    type_identifier: &str,
    type_name: &str,
    declared_data_format: Option<&str>,
    media_type_override: Option<&str>,
    is_error_state: bool,
    registry: &crate::type_system::TypeRegistry,
) -> Result<(), Error> {
    validate_required_fields(key, type_identifier, type_name)?;

    let Some(info) = registry.get(type_identifier) else {
        return Err(Error::general_error(format!(
            "Type identifier '{type_identifier}' is not registered in this build"
        ))
        .with_key(key));
    };

    // Only a **declared** format can be inconsistent. `None` means no format was chosen, so level 1
    // applies and the value's own default is used — and a type always supports its own default
    // (`every_default_is_in_supported_formats`). Resolving the absent case here instead would need
    // the value, which this function does not have: `Metadata::get_data_format` substitutes the
    // constant `bin`, and validating against that rejected every ordinary state whose format was
    // left unspecified.
    //
    // A type that declares *no* formats has no byte form at all — a UI element, an egui widget, a
    // foreign language handle. The asset layer already tolerates that by persisting metadata only,
    // so requiring such a type to name a format it cannot produce would be contradictory. The
    // identifier check still applies; only the format pairing is meaningless here, exactly as for
    // an error state.
    let unserializable = info.supported_data_formats.is_empty();
    if let Some(declared_data_format) =
        declared_data_format.filter(|_| !is_error_state && !unserializable)
    {
        if !info.supports_data_format(declared_data_format) {
            let supported = info
                .supported_data_formats
                .iter()
                .map(|f| f.as_ref())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Error::from_error(
                ErrorType::SerializationError,
                format!(
                    "Type '{type_identifier}' cannot be serialized as '{declared_data_format}'; \
                     supported formats: [{supported}]"
                ),
            )
            .with_key(key));
        }
    }

    if let Some(media_type) = media_type_override {
        validate_media_type_override(key, media_type)?;
    }
    Ok(())
}

/// Hard-tier validation for a `MetadataRecord`.
fn validate_required_metadata_fields(
    key: &Key,
    metadata: &MetadataRecord,
    registry: &crate::type_system::TypeRegistry,
) -> Result<(), Error> {
    validate_metadata_hard(
        key,
        &metadata.type_identifier,
        &metadata.type_name,
        metadata.declared_data_format(),
        metadata.declared_media_type(),
        metadata.status == Status::Error || metadata.is_error,
        registry,
    )
}

/// Hard-tier validation for the `Metadata` enum, which may hold a legacy document.
fn validate_required_metadata_fields_enum(
    key: &Key,
    metadata: &Metadata,
    registry: &crate::type_system::TypeRegistry,
) -> Result<(), Error> {
    validate_metadata_hard(
        key,
        &metadata.type_identifier()?,
        &metadata.type_name()?,
        metadata.declared_data_format().as_deref(),
        None,
        metadata.status() == Status::Error || metadata.is_error().unwrap_or(false),
        registry,
    )
}

/// Soft-tier warnings for a `MetadataRecord`.
///
/// Note the asymmetry with the `Metadata` variant below, preserved from the code this replaced:
/// the record form *fills in* an empty `media_type` from the expected value, the enum form does
/// not. Recorded rather than silently unified, because unifying it is a behaviour change and this
/// function's introduction is not.
fn add_soft_consistency_warnings(metadata: &mut MetadataRecord) {
    let effective_data_format = metadata.get_data_format();
    let expected_media_type =
        crate::media_type::file_extension_to_media_type(data_format_base(&effective_data_format))
            .to_string();
    let entries = soft_consistency_entries(
        &effective_data_format,
        metadata.extension().as_deref(),
        metadata.declared_media_type().unwrap_or(""),
        &expected_media_type,
    );
    for entry in entries {
        metadata.add_log_entry(entry);
    }
    // The record form used to fill an empty media type in. It no longer does: `None` now *means*
    // "derive", so writing the derived value back would turn every ordinary record into one
    // carrying a deliberate override, which is exactly the distinction this design added.
}

/// Soft-tier warnings for the `Metadata` enum.
fn add_soft_consistency_warnings_enum(metadata: &mut Metadata) -> Result<(), Error> {
    let effective_data_format = metadata.get_data_format();
    let expected_media_type =
        crate::media_type::file_extension_to_media_type(data_format_base(&effective_data_format))
            .to_string();
    let entries = soft_consistency_entries(
        &effective_data_format,
        metadata.extension().as_deref(),
        &metadata.get_media_type(),
        &expected_media_type,
    );
    for entry in entries {
        metadata.add_log_entry(entry)?;
    }
    Ok(())
}

/// Deserializes a stored value from its bytes, its type identifier and its *declared* data format
/// (`None` when the metadata declares none: the type's default format is used). Shared between `AssetData::try_fast_track` and
/// `AssetManager::get_any_status`'s store-fallback path, so the binary/type-identifier handling
/// (including the "bytes"-like identifiers that skip real deserialization) stays in one place.
fn deserialize_stored_value<E: Environment>(
    binary: &[u8],
    type_identifier: &str,
    declared_data_format: Option<&str>,
    registry: &crate::type_system::TypeRegistry,
) -> Result<Option<E::Value>, Error> {
    // The canonical identifier is `Bytes`; the lowercase spellings are what older stores wrote.
    // They are read but never produced, and the write path refuses them because they are not
    // registered — which is what makes this a read-side accommodation rather than an alias.
    if matches!(
        type_identifier.trim().to_ascii_lowercase().as_str(),
        "bytes" | "binary" | "bin" | "b"
    ) {
        return Ok(Some(E::Value::from_bytes(binary.to_vec())));
    }
    // A `.node` file says nothing about its format: it is read by its metadata only (design
    // `strict-tree-editing`, AC-12).
    if type_identifier.trim().is_empty()
        && declared_data_format == Some(crate::metadata::NODE_EXTENSION)
    {
        return Err(Error::general_error(
            "A .node file is read by its metadata (type and data format), and this one has none"
                .to_owned(),
        ));
    }
    // A type this build does not know is *degraded*, not an error: the bytes and the metadata are
    // kept verbatim so a minimal build can still copy, proxy and re-store data it cannot
    // interpret. Asking for a value then fails with an error naming the type. `Ok(None)` is that
    // degraded outcome.
    if !type_identifier.trim().is_empty() && !registry.contains(type_identifier) {
        return Ok(None);
    }
    // A registered type that declares no data format has no byte form in this environment: the
    // write path refuses to serialize it, so stored bytes under its identifier were written by a
    // differently configured environment. They are kept, never decoded — decoding is exactly what
    // such a registration opts out of (an untrusted codec such as pickle, turned off). No built-in
    // type is affected, since every one that can be stored declares at least one format.
    if let Some(info) = registry.get(type_identifier) {
        if info.supported_data_formats.is_empty() {
            return Ok(None);
        }
    }
    // An undeclared format means the writer used the value's own default (the level-1 rule,
    // `State::effective_data_format`), so read with the type's default too. Only a value with no
    // registered type (a raw file without metadata) falls back to `bin`.
    let data_format = match declared_data_format {
        Some(format) => format,
        None => registry
            .get(type_identifier)
            .map(|info| info.default_data_format.as_ref())
            .unwrap_or("bin"),
    };
    E::Value::deserialize_from_bytes(binary, type_identifier, data_format).map(Some)
}

/// The data format a stored record declares, for [`deserialize_stored_value`]. A record's `None`
/// means "nobody chose" and resolves to the type's default there. Legacy metadata has no such
/// distinction: its format was always derived from the filename's extension
/// (`Metadata::get_data_format`), so that extension still counts as declared.
fn stored_declared_data_format(metadata: &Metadata) -> Option<String> {
    match metadata {
        Metadata::LegacyMetadata(_) => metadata
            .declared_data_format()
            .or_else(|| metadata.extension()),
        Metadata::MetadataRecord(record) => record.declared_data_format().map(str::to_owned),
    }
}

/// [`stored_declared_data_format`] for the value stored under `key`. A `.node` file declares no
/// format of its own, so when its metadata names no type the key's `node` extension is passed on,
/// and [`deserialize_stored_value`] refuses it instead of guessing (design `strict-tree-editing`,
/// AC-12). With a type, an undeclared format is the type's default, as for any other file.
fn stored_data_format_at(key: &Key, metadata: &Metadata, type_identifier: &str) -> Option<String> {
    stored_declared_data_format(metadata).or_else(|| {
        if !type_identifier.trim().is_empty() {
            return None;
        }
        key.extension()
            .filter(|e| e == crate::metadata::NODE_EXTENSION)
    })
}

/// Why [`deserialize_stored_value`] read a value as degraded, for the messages that report it.
fn degraded_reason(type_identifier: &str, registry: &crate::type_system::TypeRegistry) -> &'static str {
    if registry.contains(type_identifier) {
        "is registered with no data format, so it has no byte form in this environment"
    } else {
        "is not registered in this build"
    }
}

/// The error a degraded stored value answers with: the type cannot be read in this environment.
/// Shared by the fast track (no recipe makes the key) and `AssetManager::get_any_status`.
fn degraded_value_error(
    key: &Key,
    type_identifier: &str,
    registry: &crate::type_system::TypeRegistry,
) -> Error {
    Error::asset_not_supported(
        key,
        format!(
            "Type identifier '{}' {}, so the stored value cannot be materialized",
            type_identifier,
            degraded_reason(type_identifier, registry)
        ),
    )
}

/// `error` with its `key` set to `key` when it names none.
fn keyed_error(mut error: Error, key: &Key) -> Error {
    if error.key.is_none() {
        error.key = Some(key.encode());
    }
    error
}

/// Why [`AssetData::try_fast_track`] declined a stored value (`AssetData::fast_track_refusal`).
#[derive(Debug, Clone)]
struct FastTrackRefusal {
    error: Error,
    /// The error stands even when a recipe makes the key (a recipe for a store directory);
    /// otherwise the recipe is evaluated and the error is only the answer when there is none.
    overrides_recipe: bool,
}

impl<E: Environment> AssetData<E> {
    /// Records that `dependency` changed after this run read it: a warning, and — the first one
    /// wins — the `dependency` of the `Direct { StaleDependency }` reason this asset gets at
    /// finalization. Shared by every path that finds a consumed dependency stale.
    fn note_stale_dependency(&mut self, dependency: DependencyKey) {
        let subject = self.expiry_subject();
        let _ = self.metadata.add_log_entry(LogEntry::warning(format!(
            "Dependency {} of {} expired during evaluation; using its stale value and \
             marking {} expired for recomputation on next access",
            dependency, subject, subject
        )));
        if self.stale_dependency.is_none() {
            self.stale_dependency = Some(dependency);
        }
    }

    /// Constructs and initializes a new AssetData
    ///
    /// Arguments:
    /// - `id`: Unique asset identifier.
    /// - `recipe`: Recipe describing how the asset should be resolved/evaluated.
    /// - `key`: `Some(key)` makes this a
    ///   [**keyed asset**](crate::assets#keyed-assets-storing-and-persistence) associated with
    ///   that key; `None` makes it non-keyed. This is the argument that decides whether the asset
    ///   can outlive the process: only a keyed asset is written to the store, and only a stored
    ///   asset can be loaded back. The caller — normally an [`AssetManager`] — knows the answer
    ///   because it knows which request the asset serves; it is recorded here and never
    ///   re-derived from `recipe`, which provider resolution may replace mid-evaluation. Read it
    ///   back with [`AssetRef::key`].
    /// - `envref`: Environment reference
    pub fn new(id: u64, recipe: Recipe, key: Option<Key>, envref: EnvRef<E>) -> Self {
        Self::new_ext(id, recipe, State::new(), key, envref)
    }

    /// Creates a temporary asset data structure: a fresh id from the environment's asset
    /// manager, a default recipe, an empty initial state, and **no key**, so it is never stored
    /// and never loadable — see [keyed assets](crate::assets#keyed-assets-storing-and-persistence).
    ///
    /// The id is unique among the manager's assets: queues and expiration tracking key on it, so
    /// two temporary assets must not share one.
    pub fn new_temporary(envref: EnvRef<E>) -> Self {
        let id = envref.get_asset_manager().next_id_for_asset();
        Self::new_ext(id, Recipe::default(), State::new(), None, envref)
    }

    /// Extended constructor of AssetData
    ///
    /// Arguments:
    /// - `id`: Unique asset identifier.
    /// - `recipe`: Recipe describing how the asset should be resolved/evaluated.
    /// - `initial_state`: Initial input state used when evaluating apply/query recipes. A
    ///   non-empty state is input the asset's identity does not describe, so the result is not
    ///   reproducible from the recipe alone and must not be reused by a later caller — which is
    ///   why an [`AssetManager::apply`] asset is never keyed.
    /// - `key`: `Some(key)` when this is a
    ///   [**keyed asset**](crate::assets#keyed-assets-storing-and-persistence) — an asset
    ///   associated with that key — `None` otherwise. Only a keyed asset is written to the store,
    ///   and only a stored asset can be loaded back, so a non-keyed asset is never persisted and
    ///   never reused. Recorded as given and never re-derived from `recipe`, which provider
    ///   resolution may replace mid-evaluation; read it back with [`AssetRef::key`].
    /// - `envref`: Environment reference used to access the store, manager, and runtime services.
    pub fn new_ext(
        id: u64,
        recipe: Recipe,
        initial_state: State<E::Value>,
        key: Option<Key>,
        envref: EnvRef<E>,
    ) -> Self {
        let (service_tx, service_rx) = mpsc::unbounded_channel();
        let (notification_tx, notification_rx) = watch::channel(AssetNotificationMessage::Initial);
        let query = if recipe.is_pure_query() {
            if let Ok(q) = recipe.get_query() {
                Arc::new(Some(q))
            } else {
                Arc::new(None)
            }
        } else {
            Arc::new(None)
        };
        let mut assetinfo = recipe
            .get_asset_info()
            .unwrap_or_else(|_| AssetInfo::default());
        assetinfo.type_identifier = initial_state.type_identifier().to_string();
        // The same test `finalize_plan` uses to keep a stateful application expanded: a non-empty
        // initial state is input the recipe does not describe, so the query is applied, not
        // self-describing (`specs/design/plan-step-state-metadata/`, AC-12).
        assetinfo.is_applied = !initial_state.is_none();
        // A keyed asset and a non-keyed query asset built from the same query are not the same
        // thing — the keyed one knows its key — so the difference must be visible in metadata,
        // not only in the runtime record.
        if let Some(key) = key.as_ref() {
            assetinfo.with_key(key.clone());
        }
        let asset = AssetData {
            id,
            envref: Arc::downgrade(&envref.0),
            recipe,
            service_tx,
            service_rx: Arc::new(Mutex::new(service_rx)),
            notification_tx,
            _notification_rx: notification_rx,
            initial_state,
            query,
            data: None,
            binary: None,
            metadata: assetinfo.into(),
            metadata_saver: Arc::new(MetadataSaver::new(std::time::Duration::from_millis(100))),
            save_in_background: true,
            progress_finalized: false,
            cancellation: Arc::new(CancellationRequest::new()),
            is_volatile: false,
            key,
            payload_path: Vec::new(),
            expiration_time: ExpirationTime::Never,
            persistence_status: PersistenceStatus::None,
            last_persistence_error: None,
            stale_dependency: None,
            run_started: None,
            consumed: Vec::new(),
            consumed_recipe_version: None,
            detached: false,
            recipe_sets_title: false,
            recipe_sets_description: false,
            inline_run_abandoned: Arc::new(AtomicBool::new(false)),
            runs_closure: false,
            pending_external_change: None,
            fast_track_refusal: None,
            evaluation_session: std::sync::Weak::new(),
            _marker: std::marker::PhantomData,
            status: Status::None,
        };

        asset
    }

    /// Returns the environment this asset belongs to.
    ///
    /// # Panics
    ///
    /// When the environment was dropped. The asset holds it weakly; use [`Self::try_get_envref`]
    /// where the asset may outlive it.
    pub fn get_envref(&self) -> EnvRef<E> {
        expect_envref(&self.envref)
    }

    /// Returns the environment this asset belongs to, or an error once it was dropped.
    pub fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        upgrade_envref(&self.envref)
    }

    /// Persists metadata updates to the configured async store.
    /// This is a throttled operation that ensures metadata is not saved too frequently.
    /// Used by: `process_service_messages` in this module.
    async fn save_metadata_to_store(&self) -> Result<(), Error> {
        // The recorded key, not a re-derivation: only a keyed asset has a place in the store.
        let key = self.key.clone();
        self.metadata_saver
            .save_immediately(self.metadata.clone(), key, self.try_get_envref()?)
            .await;
        Ok(())
    }

    /// Check if the asset has an initial value
    pub fn has_initial_value(&self) -> Result<bool, Error> {
        Ok((!self.initial_state.is_error()?) && (!self.initial_state.is_none()))
    }

    /// Check if the asset is a resource (has a key in the recipe and no initial value)
    pub fn is_resource(&self) -> Result<bool, Error> {
        if self.has_initial_value()? {
            return Ok(false);
        }

        if let Ok(Some(_key)) = self.recipe.key() {
            return Ok(true);
        }

        Ok(false)
    }

    /// Get asset info structure for the asset
    pub fn get_asset_info(&self) -> Result<AssetInfo, Error> {
        let mut assetinfo = self.metadata.get_asset_info().unwrap_or_default();
        if let Some(key) = self.key.clone() {
            assetinfo.with_key(key);
        }
        assetinfo.query = Some(self.recipe.get_query()?);
        assetinfo.status = self.status;
        Ok(assetinfo)
    }

    /// Provides a human-readable description of the asset
    pub fn asset_reference(&self) -> String {
        if self.is_resource().unwrap_or(false) {
            if let Ok(Some(key)) = self.recipe.key() {
                return format!("Resource asset {}: {}", self.id(), key);
            }
        }
        if let Ok(true) = self.is_pure_query() {
            let q = self.recipe.get_query().unwrap();
            return format!("Pure query asset {}: {}", self.id(), q);
        }
        format!("Complex asset {}: {:?}", self.id(), self.recipe)
    }

    /// This asset's identity in provenance records: its key, or its query when it has none.
    ///
    /// Never the runtime asset id, which means nothing outside this process. `None` only for an
    /// asset with neither a key nor a query (an anonymous temporary asset).
    pub(crate) fn provenance_key(&self) -> Option<DependencyKey> {
        if let Some(key) = &self.key {
            return Some(DependencyKey::from(key));
        }
        if let Some(query) = self.query.as_ref() {
            return Some(DependencyKey::from(query));
        }
        self.recipe
            .get_query()
            .ok()
            .map(|query| DependencyKey::from(&query))
    }

    /// The subject an expiry log line names: this asset's key, else its query — never its id.
    /// Attach this asset's identity to `error`'s `query` field: its key when keyed, else its
    /// query. An asset with neither leaves the field unset.
    pub(crate) fn identify_in_error(&self, error: Error) -> Error {
        if let Some(key) = &self.key {
            return error.with_key(key);
        }
        if let Some(query) = self.query.as_ref() {
            return error.with_query(query);
        }
        match self.recipe.get_query() {
            Ok(query) => error.with_query(&query),
            Err(_) => error,
        }
    }

    pub(crate) fn expiry_subject(&self) -> String {
        if let Some(key) = &self.key {
            return key.to_string();
        }
        if let Some(query) = self.query.as_ref() {
            return query.encode();
        }
        match self.recipe.get_query() {
            Ok(query) => query.encode(),
            Err(_) => "an anonymous asset".to_string(),
        }
    }

    /// Record `reason` in this asset's metadata through the asset manager's
    /// [`AssetManager::record_expiry`].
    ///
    /// Called with this `AssetData` already borrowed from its `data` write lock, so the reason is
    /// written in the same transaction as the status. The manager and the subject come from
    /// `self`, never from the `AssetRef` accessors (`get_envref`, `key`), which would take the
    /// same lock again and deadlock.
    fn record_expiry(&mut self, reason: &ExpiryReason) {
        // Teardown: with the environment gone there is no manager to record through.
        let Ok(envref) = self.try_get_envref() else {
            return;
        };
        let manager = envref.get_asset_manager();
        let subject = self.expiry_subject();
        manager.record_expiry(&mut self.metadata, &subject, reason);
    }

    /// Check if the asset is a pure query (no initial value and recipe is a pure query)
    pub fn is_pure_query(&self) -> Result<bool, Error> {
        Ok((!self.has_initial_value()?) && self.recipe.is_pure_query())
    }

    /// Helper method to clean the data used in the fast-track
    fn clear_fast_track_payload(&mut self) {
        self.data = None;
        self.binary = None;
        self.metadata = Metadata::new().into();
        self.status = Status::None;
    }

    /// Decline the fast track: clear what it loaded and record why (`None`: no value is stored).
    fn decline_fast_track(&mut self, refusal: Option<FastTrackRefusal>) {
        self.clear_fast_track_payload();
        self.fast_track_refusal = refusal;
    }

    /// Decline with an error that is the answer only when no recipe makes the key.
    fn decline_fast_track_with(&mut self, error: Error) {
        self.decline_fast_track(Some(FastTrackRefusal {
            error,
            overrides_recipe: false,
        }));
    }

    /// Make this asset describe a store directory: status `Directory`, value none, `is_dir`.
    fn become_directory(&mut self) {
        self.data = Some(Arc::new(E::Value::none()));
        self.binary = None;
        self.status = Status::Directory;
        if let Metadata::MetadataRecord(ref mut record) = self.metadata {
            record.status = Status::Directory;
            record.is_dir = true;
        }
        retype_as_none::<E>(&mut self.metadata);
    }

    /// This tries to get an asset value by quickly evaluation strategies.
    /// For example, if the asset is a resource an attempt is made to deserialize it.
    /// These strategies are tried before the asset is queued for evaluation.
    /// A queue might be occupied by long running tasks, so it is beneficial
    /// to try to load the asset quickly.
    /// If the asset becomes available after the fast track attempt, it is not queued.
    ///
    /// The purpose of the fast track is to avoid unnecessary queuing of assets
    /// and thus prevent blocking of assets that are in store (i.e. they are ready, just not loaded).
    /// For example - if the queue is blocked by long running task(s),
    /// a server can still reply immediately if the asset is in the store.
    /// This can be generalized further to support volatile and fast queries.
    /// Whether a recorded dependency is in a state that forbids reusing this stored asset.
    ///
    /// **Inconclusive is not expired, and that is the load-bearing rule.** A dependency node that
    /// is not store-addressable — a command-implementation node such as
    /// `ns-dep/command_impl---world`, which nearly every asset has — or one the store holds no
    /// metadata for, is *not evidence of staleness*. Answering `true` for those would refuse the
    /// fast track for almost every asset: every result would still be correct, merely recomputed,
    /// so nothing would fail and the loss would surface as "everything got slow". Fail open on
    /// absence, closed only on positive evidence. `fast_track_succeeds_for_a_ready_stored_asset`
    /// and `fast_track_proceeds_when_the_dependency_check_is_inconclusive` guard this.
    ///
    /// The manager is consulted first and settles the question when it answers: it is the
    /// authority on status, so a live asset needs no store read.
    ///
    /// One level only. A dependency that is itself fast-tracked runs this same check on its own
    /// dependencies, and in-process transitive staleness is the dependency manager's cascade.
    async fn dependency_blocks_fast_track(
        &self,
        manager: &Arc<E::AssetManager>,
        dep_key: &DependencyKey,
    ) -> bool {
        if dep_key.is_dir_key() {
            // A listing has no status; its staleness is a version question, answered by the
            // audit (`dependency_version`), not by this status check.
            return false;
        }
        let Ok(key) = Key::try_from(dep_key) else {
            return false; // not store-addressable — inconclusive
        };
        if let Some(asset) = manager.lookup_key_asset(&key) {
            return !Self::status_permits_reuse(asset.status().await);
        }
        // Teardown: with no environment there is no store to consult — inconclusive.
        let Ok(envref) = self.try_get_envref() else {
            return false;
        };
        match envref.get_async_store().get_metadata(&key).await {
            // A stored `Recipe` is a computed value that was removed with its version kept
            // (`AssetManager::remove`): the dependent was built from that version, so, like a key
            // the store does not hold, it does not block.
            Ok(metadata) if metadata.status() == Status::Recipe => false,
            // No status (a file with no metadata, or a record written without one): whether it
            // is reusable depends on its bytes, which are not read here — inconclusive.
            Ok(metadata) if metadata.status() == Status::None => false,
            Ok(metadata) => !Self::status_permits_reuse(metadata.status()),
            Err(_) => false, // absent or unreadable — inconclusive
        }
    }

    /// The statuses a stored value may be reused from — the same bar `try_fast_track` applies to
    /// the asset itself, so a dependency must clear what the dependent must. Reusing the predicate
    /// rather than testing for `Expired` also covers `Volatile` (never meant to be reused),
    /// `Error` and `Cancelled`, without a second list that can drift out of step with the first.
    fn status_permits_reuse(status: Status) -> bool {
        matches!(
            status,
            Status::Ready | Status::Source | Status::Override
        )
    }

    /// Lays a source recipe's title and description over the loaded metadata and marks the
    /// value `Source`. Used by `try_fast_track`.
    fn adopt_source_declaration(&mut self, recipe: &Recipe) -> Result<(), Error> {
        self.recipe_sets_title = !recipe.title.is_empty();
        self.recipe_sets_description = !recipe.description.is_empty();
        self.status = Status::Source;
        self.metadata.set_status(Status::Source)?;
        if let Metadata::MetadataRecord(metadata) = &mut self.metadata {
            if !recipe.title.is_empty() {
                metadata.with_title(recipe.title.clone());
            }
            if !recipe.description.is_empty() {
                metadata.with_description(recipe.description.clone());
            }
        }
        Ok(())
    }

    pub async fn try_fast_track(&mut self) -> Result<bool, Error> {
        eprintln!("Trying fast track for asset {}", self.id());
        self.fast_track_refusal = None;
        if !self.is_resource()? {
            // TODO: support for quick plans
            eprintln!("Asset {} is not a resource, cannot fast track", self.id());
            return Ok(false); // If asset is not a resource, it can't be just loaded
        }

        let store = self.try_get_envref()?.get_async_store();
        if let Ok(Some(key)) = self.recipe.key() {
            eprintln!("Asset {} is a resource with key {}", self.id(), key);
            if store.contains(&key).await? {
                eprintln!("Asset {} exists in the store, loading", self.id());
                // Asset exists in the store, load binary and metadata
                let (binary, mut metadata) = match store.get(&key).await {
                    Ok(entry) => entry,
                    // Metadata without a data object (STORE_SEMANTICS §2): a value with no byte
                    // form, stored metadata-only by `set_state`. There is nothing to load, so the
                    // recipe re-derives it — not an error, and not corruption.
                    Err(e) if e.error_type == ErrorType::KeyNotFound => {
                        // A store directory is contained and has no data object either.
                        if store.is_dir(&key).await? {
                            return self.fast_track_directory(&key).await;
                        }
                        eprintln!(
                            "Asset {} at {} is stored without bytes; recomputing",
                            self.id(),
                            key
                        );
                        self.decline_fast_track(None);
                        return Ok(false);
                    }
                    Err(e) => return Err(e),
                };
                // Bytes stored with no status (a file with no metadata) read as `Source`, or as
                // `Ready` when the key has a recipe, before the reuse check below.
                adopt_stored_status(&*self.try_get_envref()?.get_asset_manager(), &key, &mut metadata)
                    .await?;
                let stored_status = metadata.status();
                if !matches!(
                    stored_status,
                    Status::Ready | Status::Source | Status::Override
                ) {
                    eprintln!(
                        "Asset {} has stored status {:?}, fast-track disabled",
                        self.id(),
                        stored_status
                    );
                    let refusal = match stored_status {
                        Status::Error | Status::Cancelled => metadata
                            .error_result()
                            .err()
                            .map(|e| keyed_error(e, &key))
                            .unwrap_or_else(|| Error::status_conflict(&key, stored_status, "read")),
                        // No value is stored (a removed computed value keeps `Recipe`).
                        status if !status.has_data() => {
                            self.decline_fast_track(None);
                            return Ok(false);
                        }
                        status => Error::status_conflict(&key, status, "read"),
                    };
                    self.decline_fast_track_with(refusal);
                    return Ok(false);
                }

                let type_identifier = metadata.type_identifier()?;
                let data_format = stored_data_format_at(&key, &metadata, &type_identifier);
                let registry_owner = self.try_get_envref()?;
                let value = match deserialize_stored_value::<E>(
                    &binary,
                    &type_identifier,
                    data_format.as_deref(),
                    registry_owner.get_type_registry(),
                ) {
                    Ok(Some(value)) => value,
                    Ok(None) => {
                        // Degraded: no byte form for this type here. Do not fast-track a value
                        // that cannot be materialized; the store entry stays readable as bytes.
                        eprintln!(
                            "Asset {} fast-track: type identifier '{}' {}; keeping bytes only",
                            self.id(),
                            type_identifier,
                            degraded_reason(&type_identifier, registry_owner.get_type_registry())
                        );
                        self.decline_fast_track_with(degraded_value_error(
                            &key,
                            &type_identifier,
                            registry_owner.get_type_registry(),
                        ));
                        return Ok(false);
                    }
                    Err(e) => {
                        eprintln!(
                            "Asset {} fast-track failed to deserialize stored value (treated as corrupted): {}",
                            self.id(),
                            e
                        );
                        self.decline_fast_track_with(keyed_error(e, &key));
                        return Ok(false);
                    }
                };

                let envref = self.try_get_envref()?;
                let manager = envref.get_asset_manager();
                let dm = manager.dependency_manager();

                // Part G: the bytes are in hand, so check them against the recorded version.
                // Only the decision and the in-memory adoption happen here; the store write,
                // the version map and the cascade are applied by `AssetRef::fast_track` after
                // this asset's `data` lock is dropped (see `pending_external_change`).
                let mut metadata = metadata;
                let mut stored_status = stored_status;
                let mut adopted_external_change = false;
                if let Some((actual, action)) =
                    decide_external_change(&*manager, &key, &binary, &metadata).await?
                {
                    let recorded = metadata.version().unwrap_or_else(Version::unknown);
                    self.pending_external_change = Some(PendingExternalChange {
                        key: key.clone(),
                        recorded: metadata.clone(),
                        actual,
                        action: action.clone(),
                    });
                    match action {
                        ExternalChangeAction::Delete => {
                            eprintln!(
                                "Asset {}: content of {} changed outside Liquers and is treated \
                                 as corrupted; recomputing",
                                self.id(),
                                key
                            );
                            self.decline_fast_track_with(keyed_error(
                                Error::general_error(format!(
                                    "The content of '{}' changed outside Liquers and is treated as \
                                     corrupted, and no recipe recomputes it",
                                    key
                                )),
                                &key,
                            ));
                            return Ok(false);
                        }
                        ExternalChangeAction::AcceptAsInput { .. }
                        | ExternalChangeAction::ConvertToOverride { .. } => {
                            adopt_external_change(&mut metadata, &key, recorded, &action);
                            stored_status = metadata.status();
                            adopted_external_change = true;
                        }
                    }
                }

                self.binary = Some(Arc::new(binary));
                self.data = Some(Arc::new(value));
                self.status = stored_status;
                self.metadata = metadata;

                // Validate stored dependencies against the DM

                if let Metadata::MetadataRecord(ref mr) = self.metadata {
                    for dep_record in mr.get_dependencies() {
                        let canonical_key = dep_record.key.clone().canonical();
                        if let Some(dm_version) = dm.get_version(&canonical_key).await {
                            if !dm_version.matches(&dep_record.version) {
                                eprintln!(
                                    "Asset {} stale: dependency {} version mismatch (stored={:?}, DM={:?})",
                                    self.id(), dep_record.key, dep_record.version, dm_version
                                );
                                let message = format!(
                                    "The stored value of '{}' is stale (dependency {} changed), and no recipe recomputes it",
                                    key, dep_record.key
                                );
                                self.decline_fast_track_with(keyed_error(
                                    Error::general_error(message),
                                    &key,
                                ));
                                return Ok(false); // Force re-evaluation
                            }
                        } else if manager.dependency_audit_policy() == DependencyAuditPolicy::OnLoad
                            && dep_record.key.is_store_resolvable()
                            && !dep_record.version.is_unknown()
                        {
                            // The map does not know this dependency: the dependency manager
                            // resolves it from the store — its stored version and, recursively,
                            // everything it recorded — and registers what it confirms. A recorded
                            // unknown is compatible, so it is not asked at all. A stored version is
                            // compared by equality, not `Version::matches`, which would accept a
                            // current 0; a dependency with no durable version refuses.
                            let holds = match manager.stored_dependency_state(&dep_record.key).await {
                                StoredDependencyState::Known(version) => {
                                    version.matches(&dep_record.version)
                                }
                                StoredDependencyState::Confirmed(version) => {
                                    version == dep_record.version
                                }
                                StoredDependencyState::Stale { .. }
                                | StoredDependencyState::Unresolvable => false,
                            };
                            if !holds {
                                eprintln!(
                                    "Asset {} stale (on_load): dependency {} differs from the recorded version {:?}, or something it depends on does",
                                    self.id(),
                                    dep_record.key,
                                    dep_record.version
                                );
                                let message = format!(
                                    "The stored value of '{}' is stale (dependency {} changed), and no recipe recomputes it",
                                    key, dep_record.key
                                );
                                self.decline_fast_track_with(keyed_error(
                                    Error::general_error(message),
                                    &key,
                                ));
                                return Ok(false);
                            }
                        }
                        // The version check above answers "was this dependency recomputed into
                        // different content?" and is silent on "is it stale *right now*?" — the
                        // state of a dependency that expired and has not been recomputed, where
                        // there is no version change to detect. In-process the manager's cascade
                        // hides that; across a restart nothing does, and this asset would be
                        // served as fresh on data the system knows is stale.
                        if self.dependency_blocks_fast_track(&manager, &dep_record.key).await {
                            eprintln!(
                                "Asset {} stale: dependency {} is not in a reusable state",
                                self.id(),
                                dep_record.key
                            );
                            let message = format!(
                                "The stored value of '{}' is stale (dependency {} is not in a reusable state), and no recipe recomputes it",
                                key, dep_record.key
                            );
                            self.decline_fast_track_with(keyed_error(
                                Error::general_error(message),
                                &key,
                            ));
                            return Ok(false);
                        }
                    }
                }

                // Dependencies are consistent — register in DM
                {
                    let dep_key = DependencyKey::from(&key);
                    let loaded_version = self.metadata.version();
                    // An adopted outside change registers its version when it is applied, with
                    // its own cause (`UpdatedInStore`); registering it here would cascade first
                    // with `Updated`.
                    let registered_version = if adopted_external_change {
                        None
                    } else {
                        loaded_version
                    };
                    if let Some(version) = registered_version {
                        let expired = dm.register_version(&dep_key, version).await;
                        manager
                            .expire_dependencies_result(expired, ExpiryCause::Updated { version })
                            .await;
                    }
                    let deps = self.metadata.get_dependencies();
                    if !deps.is_empty() {
                        let expired = dm.load_from_records(&dep_key, deps).await;
                        manager
                            .expire_dependencies_result(
                                expired,
                                ExpiryCause::Updated {
                                    version: loaded_version.unwrap_or(Version::unknown()),
                                },
                            )
                            .await;
                    }
                }

                // A source recipe gives the loaded data its title and description, in the
                // asset's metadata only (the store's record is not changed), and the status
                // `Source` (`specs/design/recipe-tree/`, AC-27). A provider error leaves the data
                // as plain stored data.
                if let Ok(Some(recipe)) = envref
                    .get_recipe_provider()
                    .recipe_opt(&key, envref.clone())
                    .await
                {
                    if recipe.is_source_declaration() {
                        self.adopt_source_declaration(&recipe)?;
                    }
                }

                self.notification_tx
                    .send(AssetNotificationMessage::JobFinished)
                    .map_err(|e| {
                        Error::general_error(format!(
                            "Failed to send job finished notification: {}",
                            e
                        ))
                        .with_query(&key.into())
                    })?;
                eprintln!("Asset {} loaded successfully", self.id());
                return Ok(true);
            } else {
                eprintln!("Asset {} does not exist in the store", self.id());
            }
        }
        Ok(false)
    }

    /// The fast track for a key the store holds as a directory.
    ///
    /// With no recipe the asset becomes a `Directory` state at once — no job, value none — which
    /// the next action receives. A recipe for a directory key is not supported: the fast track
    /// declines with an `AssetNotSupported` refusal that stands even though a recipe exists, so
    /// the evaluation fails through the normal path instead of running the recipe.
    async fn fast_track_directory(&mut self, key: &Key) -> Result<bool, Error> {
        let envref = self.try_get_envref()?;
        if envref
            .get_recipe_provider()
            .recipe_opt(key, envref.clone())
            .await?
            .is_some()
        {
            eprintln!(
                "Asset {}: {} is a store directory and a recipe also produces it",
                self.id(),
                key
            );
            self.decline_fast_track(Some(FastTrackRefusal {
                error: Error::asset_not_supported(
                    key,
                    format!(
                        "'{}' is a store directory and a recipe also produces it; a recipe for a \
                         directory key is not supported",
                        key
                    ),
                ),
                overrides_recipe: true,
            }));
            return Ok(false);
        }
        // The store describes the directory (its listing in `children`, its facts); keep that, as
        // `-R-meta/<dir>` would show it. A store that cannot describe it leaves the asset's own.
        match envref.get_async_store().get_metadata(key).await {
            Ok(Metadata::MetadataRecord(mut record)) => {
                record.with_key(key.clone());
                self.metadata = Metadata::MetadataRecord(record).into();
            }
            Ok(Metadata::LegacyMetadata(_)) => {}
            Err(e) => eprintln!(
                "Asset {}: no store metadata for the directory {}: {}",
                self.id(),
                key,
                e
            ),
        }
        self.become_directory();
        self.notification_tx
            .send(AssetNotificationMessage::JobFinished)
            .map_err(|e| {
                Error::general_error(format!(
                    "Failed to send job finished notification: {}",
                    e
                ))
                .with_query(&key.into())
            })?;
        eprintln!("Asset {} is the store directory {}", self.id(), key);
        Ok(true)
    }

    /// Get a reference to the asset data
    pub fn to_ref(self) -> AssetRef<E> {
        AssetRef::new(self)
    }

    /// Get a clone of the service sender for internal control
    pub fn service_sender(&self) -> mpsc::UnboundedSender<AssetServiceMessage> {
        self.service_tx.clone()
    }

    /// Subscribe to the notifications.
    pub fn subscribe_to_notifications(&self) -> watch::Receiver<AssetNotificationMessage> {
        self.notification_tx.subscribe()
    }

    /// Set the status
    /// Does not send any notifications.
    pub fn set_status(&mut self, status: Status) -> Result<(), Error> {
        if status != self.status {
            eprintln!(
                "Asset {} status changed from {:?} to {:?}",
                self.id(),
                self.status,
                status
            );
            self.note_run_phase(status);
            self.status = status;
            self.metadata.set_status(status)?;
        }
        Ok(())
    }

    /// Track the run's start for the stale-run policy: a run starts on the first move into
    /// `Dependencies` or `Processing`, and a move back to `Recipe` or `Submitted` (a repaired or
    /// re-parked run) forgets it, together with what it consumed.
    fn note_run_phase(&mut self, status: Status) {
        match status {
            Status::Dependencies | Status::Processing => {
                if self.run_started.is_none() {
                    self.run_started = Some(chrono::Utc::now());
                }
            }
            Status::Recipe | Status::Submitted => {
                self.run_started = None;
                self.consumed.clear();
                self.consumed_recipe_version = None;
            }
            Status::None
            | Status::Partial
            | Status::Directory
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Cancelled
            | Status::Source
            | Status::Override
            | Status::Volatile => {}
        }
    }

    /// Record that the current run consumed `record.key` at `record.version`: one record per
    /// key, and a concrete version replaces an unknown one, as the run's dependency records do.
    pub(crate) fn note_consumed(&mut self, record: DependencyRecord) {
        match self.consumed.iter_mut().find(|r| r.key == record.key) {
            Some(existing) => {
                if existing.version.is_unknown() || !record.version.is_unknown() {
                    existing.version = record.version;
                }
            }
            None => self.consumed.push(record),
        }
    }

    /// Whether a change of `via` to `new_version` makes the current run stale. `via` must have
    /// been consumed. With no version to compare (`None`: an explicit expiry, a deadline, a
    /// removal, or a cascade from further up), the change is taken as real. With one, the run is
    /// stale only if it read a known, different version: a recorded unknown version cannot tell a
    /// first sighting of the dependency's version (as when the run's own read registers it) from
    /// a change, and the completion-time check (`superseded_record`) remains for that case.
    fn consumed_stale(&self, via: &DependencyKey, new_version: Option<Version>) -> bool {
        match self.consumed.iter().find(|r| &r.key == via) {
            None => false,
            Some(read) => match new_version {
                None => true,
                Some(version) => !read.version.is_unknown() && read.version != version,
            },
        }
    }

    /// Poll the current state without any async operations.
    /// Returns None if data or metadata is not available.
    pub fn poll_state(&self) -> Option<State<E::Value>> {
        match self.status.read_exposure() {
            ReadExposure::Value => self.exposed_value_state(),
            ReadExposure::MetadataOnly => self.metadata_only_state(),
            // Expired is a cache miss for normal reads — see `poll_state_any_status` for the
            // explicit recovery read that still returns this data.
            ReadExposure::Expired => None,
            ReadExposure::Pending => None,
        }
    }

    /// The state exposed when a real value is available. `None` if the value is absent.
    fn exposed_value_state(&self) -> Option<State<E::Value>> {
        if let Some(data) = &self.data {
            let mut metadata = self.metadata.clone();
            metadata.with_type_identifier(data.identifier().to_string());
            metadata.with_type_name(data.type_name().to_string());

            Some(State::from_parts(data.clone(), Arc::new(metadata)))
        } else {
            None
        }
    }

    /// The no-value state carrying meaningful metadata, for `ReadExposure::MetadataOnly`.
    ///
    /// `Directory` stamps a `dir` type identifier; `Error` and `Cancelled` do not. That
    /// distinction predates the classifier and is preserved here deliberately — the inner match
    /// is why `MetadataOnly` cannot be collapsed into a single flat arm.
    fn metadata_only_state(&self) -> Option<State<E::Value>> {
        let mut metadata = self.metadata.clone();
        match self.status {
            Status::Directory => {
                metadata.with_type_identifier("dir".to_string());
            }
            Status::Error | Status::Cancelled => {}
            Status::None
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Storing
            | Status::Expired
            | Status::Ready
            | Status::Source
            | Status::Override
            | Status::Volatile => {
                // Not MetadataOnly; unreachable via `poll_state`. Returning None keeps this
                // total without inventing a state for a status that has no metadata-only form.
                return None;
            }
        }
        Some(State::from_parts(
            Arc::new(E::Value::none()),
            Arc::new(metadata),
        ))
    }

    /// Like `poll_state()`, but also returns data for `Status::Expired` — the explicit
    /// "I know it's expired, give it to me anyway" recovery read. Not gated to keyed assets;
    /// the keyed-only restriction lives in the manager-level `AssetManager::get_any_status`.
    pub fn poll_state_any_status(&self) -> Option<State<E::Value>> {
        match self.status.read_exposure() {
            ReadExposure::Expired => self.exposed_value_state(),
            ReadExposure::Value | ReadExposure::MetadataOnly | ReadExposure::Pending => {
                self.poll_state()
            }
        }
    }

    /// Whether cancellation of the current run has been requested and not yet overtaken by a
    /// successful finish.
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_requested()
    }

    /// Put an in-flight asset into its terminal `Cancelled` status, recording `cause`. Returns
    /// whether it did; an asset that already finished is left as it is. The caller notifies.
    fn mark_cancelled(&mut self, cause: Error) -> bool {
        if !is_in_flight(self.status) {
            return false;
        }
        self.data = None;
        self.binary = None;
        self.status = Status::Cancelled;
        self.metadata.with_cancellation(cause);
        retype_as_none::<E>(&mut self.metadata);
        self.metadata
            .set_primary_progress(&ProgressEntry::done("Cancelled".to_string()));
        true
    }

    /// Ends a closure asset whose inline run was dropped: `Cancelled`, with its waiters released.
    /// Used by `InlineRunClaim::drop` and, when that could not take the lock, by the readers.
    fn cancel_dropped_closure_run(&mut self) {
        let cause = self.identify_in_error(Error::cancelled(
            "the closure run was dropped".to_string(),
        ));
        self.cancellation.request(cause.clone());
        if self.mark_cancelled(cause) {
            let _ = self
                .notification_tx
                .send(AssetNotificationMessage::StatusChanged(Status::Cancelled));
            let _ = self.notification_tx.send(AssetNotificationMessage::JobFinished);
        }
    }

    /// Poll the cached binary data and metadata without any async operations.
    ///
    /// Subject to the same expiration contract as [`Self::poll_state`]: bytes are exposed only
    /// for the statuses that expose a value at all (`Ready`, `Source`, `Override`, `Volatile` —
    /// see [Status and reads](crate::assets#status-and-reads)). Retained expired bytes are
    /// reachable through [`Self::poll_binary_any_status`]; the persistence path reads them
    /// unconditionally through a crate-internal accessor.
    ///
    /// Returns `None` if no binary is cached, or if the status does not permit exposing it.
    pub fn poll_binary(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        match self.status.read_exposure() {
            ReadExposure::Value => self.binary_unchecked(),
            // A metadata-only state has no binary counterpart; expired bytes need the explicit
            // recovery read; pending statuses have nothing to expose yet.
            ReadExposure::MetadataOnly => None,
            ReadExposure::Expired => None,
            ReadExposure::Pending => None,
        }
    }

    /// Like [`Self::poll_binary`], but also returns retained bytes for `Status::Expired` — the
    /// explicit "I know it is expired, give it to me anyway" recovery read, and the binary twin of
    /// [`Self::poll_state_any_status`].
    ///
    /// This does **not** serialize: it reports what is cached. `AssetRef::get_binary_any_status`
    /// is the variant that materialises bytes from a retained value.
    pub fn poll_binary_any_status(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        match self.status.read_exposure() {
            ReadExposure::Expired => self.binary_unchecked(),
            ReadExposure::Value | ReadExposure::MetadataOnly | ReadExposure::Pending => {
                self.poll_binary()
            }
        }
    }

    /// Status-blind access to the cached binary, for the persistence path.
    ///
    /// This is **not** a read of the asset's exposed value, so it deliberately does not consult
    /// [`ReadExposure`]: writing bytes to the store must not depend on whether a reader would be
    /// allowed to see them. `AssetRef::set_state` persists with whatever status the caller
    /// supplies, so those two concerns genuinely come apart. Named after the precedent set by
    /// [`State::data_unchecked`] — bypassing a guard should be visible at the call site.
    pub(crate) fn binary_unchecked(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        let mut metadata = self.metadata.clone();
        if let Some(data) = self.data.as_ref() {
            metadata.with_type_identifier(data.identifier().to_string());
        }
        self.binary.clone().zip(Some(Arc::new(metadata)))
    }

    /// Reset the asset data, binary and metadata.
    /// Status is set to None.
    pub fn reset(&mut self) {
        self.data = None;
        self.binary = None;
        self.metadata = Metadata::new().into();
        self.status = Status::None;
        self.persistence_status = PersistenceStatus::None;
        self.last_persistence_error = None;
        self.recipe_sets_title = false;
        self.recipe_sets_description = false;
        // Per-run: a reused asset's next run must apply its in-run progress again.
        self.progress_finalized = false;
        self.notification_tx
            .send(AssetNotificationMessage::Initial)
            .ok();
    }

    /// Sets the persistence status
    /// Optionally an error can be set for [PersistenceStatus::NotPersisted]
    /// For non-serializable and non-persisted status a warning is added to the log.
    /// Used by: `persist_with_status_tracking`, `record_persistence_result`
    ///
    /// Arguments:
    /// - `status`: Target status to store on the asset/metadata.
    /// - `error`: Error value to classify, record, or propagate.
    fn set_persistence_status(&mut self, status: PersistenceStatus, error: Option<Error>) {
        self.persistence_status = status;
        self.last_persistence_error = error.clone();
        match status {
            PersistenceStatus::None | PersistenceStatus::Persisted => {}
            PersistenceStatus::NonSerializable | PersistenceStatus::NotPersisted => {
                let detail = if let Some(e) = error.as_ref() {
                    format!(": {}", e.to_string())
                } else {
                    "".to_owned()
                };
                let message = format!(
                    "Persistence status {:?} for {}{}",
                    status,
                    self.asset_reference(),
                    detail
                );
                let mut entry = if let Some(e) = error {
                    LogEntry::from_error(&e)
                } else {
                    LogEntry::warning(message.clone())
                };
                entry.message = message;
                entry.kind = LogEntryKind::Warning;
                let _ = self.metadata.add_log_entry(entry);
            }
        }
    }

    /// Returns the runtime-unique asset id assigned by its manager.
    fn id(&self) -> u64 {
        self.id
    }
}

/// Cloneable strong handle to one runtime asset.
///
/// Clones share the same [`AssetData`], unique [`Self::id`], and notification
/// channel. Managers return this handle before or after evaluation depending on
/// their [`EvalMode`]. Use [`Self::get`] to wait for state, polling methods for a
/// snapshot, and [`Self::subscribe_to_notifications`] for change wake-ups.
pub struct AssetRef<E: Environment> {
    id: u64,
    /// Shared low-level asset record.
    ///
    /// Direct locking is available for framework integration, but mutation can
    /// bypass lifecycle notifications and persistence bookkeeping.
    pub data: Arc<RwLock<AssetData<E>>>,
}

/// What a dependency audit checked and what it invalidated.
///
/// A plain owned struct with no borrowed lifetimes: this is public API from the moment it ships,
/// and it names what happened rather than counting it, so a later caller does not have to
/// reconstruct the detail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditReport {
    /// The dependency keys whose versions the audit tried to resolve.
    pub checked: Vec<crate::metadata::DependencyKey>,
    /// The keys expired as a result, including transitive ones. Always empty in
    /// [`AuditMode::ReportOnly`].
    pub expired: Vec<crate::metadata::DependencyKey>,
    /// The direct edges found stale, one per (dependency, dependent) pair. In
    /// [`AuditMode::ReportOnly`] this is what *would* have been expired directly.
    pub findings: Vec<AuditFinding>,
}

/// What a dependency audit does with what it finds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuditMode {
    /// Expire what is found stale (the behaviour of `trigger_dependency_audit`).
    #[default]
    Expire,
    /// Change nothing: no version is registered, no edge removed, nothing expired. Only
    /// [`AuditReport::findings`] (and `checked`) is filled.
    ReportOnly,
}

/// One edge an audit found stale: `dependent` recorded `expected` for `dependency`, and the
/// current version is `found` (`Version::unknown()` when the dependency has none).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditFinding {
    /// The dependency whose current version was compared.
    pub dependency: crate::metadata::DependencyKey,
    /// The dependent whose recorded version disagrees.
    pub dependent: crate::metadata::DependencyKey,
    /// The version the dependent recorded for `dependency`.
    pub expected: crate::metadata::Version,
    /// The current version of `dependency` (`Version::unknown()` when it has none).
    pub found: crate::metadata::Version,
}

impl AuditFinding {
    pub fn new(
        dependency: crate::metadata::DependencyKey,
        dependent: crate::metadata::DependencyKey,
        expected: crate::metadata::Version,
        found: crate::metadata::Version,
    ) -> Self {
        AuditFinding {
            dependency,
            dependent,
            expected,
            found,
        }
    }
}

/// What the dependency manager concludes about a dependency, from everything it knows plus the
/// stored dependency records reachable from it ([`AssetManager::stored_dependency_state`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoredDependencyState {
    /// The dependency manager already holds a version: authoritative, nothing was read.
    Known(crate::metadata::Version),
    /// Stored with a durable version, and every recorded dependency, recursively, still holds.
    /// The version and the dependency's edges are now registered in the dependency manager.
    Confirmed(crate::metadata::Version),
    /// Stored, but `dependency` — this key or one upstream of it — no longer holds what was
    /// recorded. Nothing is registered for it.
    Stale {
        version: crate::metadata::Version,
        dependency: crate::metadata::DependencyKey,
    },
    /// No durable version to go by: absent from the store, unversioned, unreadable, not
    /// store-resolvable, or on a cycle of stored records.
    Unresolvable,
}

/// The state shared by one run of the stored-records walk: the keys on the current path and the
/// keys already concluded. A store audit shares one across every key it checks.
pub(crate) struct StoredWalkMemo {
    on_path: HashSet<crate::metadata::DependencyKey>,
    done: HashMap<crate::metadata::DependencyKey, StoredDependencyState>,
    /// Whether a confirmed value is registered in the dependency manager. Off for an
    /// `AuditMode::ReportOnly` audit, which must change nothing.
    register: bool,
}

impl StoredWalkMemo {
    pub(crate) fn new(register: bool) -> Self {
        StoredWalkMemo {
            on_path: HashSet::new(),
            done: HashMap::new(),
            register,
        }
    }
}

/// A stored value whose records are being checked by the stored-records walk.
struct StoredFrame {
    key: crate::metadata::DependencyKey,
    version: crate::metadata::Version,
    records: Vec<crate::metadata::DependencyRecord>,
    next: usize,
    /// The dependency that broke one of `records`, once one has.
    broken: Option<crate::metadata::DependencyKey>,
}

/// What one key's own metadata says, before its records are checked.
enum StoredLeaf {
    Final(StoredDependencyState),
    Expand(StoredFrame),
}

/// Whether `record` still holds given its dependency's state; the dependency that broke it if not.
fn stored_record_breaks(
    record: &crate::metadata::DependencyRecord,
    state: &StoredDependencyState,
) -> Option<crate::metadata::DependencyKey> {
    match state {
        StoredDependencyState::Known(version) => {
            (!version.matches(&record.version)).then(|| record.key.clone())
        }
        // Equality, not `matches`: a stored 0 has no durable version to vouch for the record.
        StoredDependencyState::Confirmed(version) => {
            (*version != record.version).then(|| record.key.clone())
        }
        StoredDependencyState::Stale { dependency, .. } => Some(dependency.clone()),
        // A missing intermediate is a stale upstream; a key no store can answer (a command
        // without a version) is compatible, as it is for the fast track.
        StoredDependencyState::Unresolvable => {
            record.key.is_store_resolvable().then(|| record.key.clone())
        }
    }
}

/// One level of [`AssetManager::refresh_listing_version`]: read the listing of `dir`, whose
/// version `dep_key` is registered, register its new version and expire what it moved. Returns
/// whether the listing is now empty, or `None` when it could not be read (reported on stderr).
async fn refresh_one_listing<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    dir: &Key,
    dep_key: &crate::metadata::DependencyKey,
) -> Option<bool> {
    match manager.listdir(dir).await {
        Ok(names) => {
            let version = crate::dependencies::DependencyManager::<E>::listing_version(&names);
            let expired = manager
                .dependency_manager()
                .register_version(dep_key, version)
                .await;
            manager
                .expire_dependencies_result(expired, ExpiryCause::Updated { version })
                .await;
            Some(names.is_empty())
        }
        Err(error) => {
            eprintln!(
                "Could not refresh the listing version of '{}' after a write: {}",
                dir, error
            );
            None
        }
    }
}

/// The nearest strict ancestor of `dir` (up to and including the root) whose listing has a
/// registered version, if any. Version-map reads only, no I/O.
async fn nearest_registered_ancestor_listing<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    dir: &Key,
) -> Option<Key> {
    let mut ancestor = dir.clone();
    while !ancestor.is_empty() {
        ancestor = ancestor.parent();
        let dep_key = crate::metadata::DependencyKey::from_dir_key(&ancestor);
        if manager.dependency_manager().get_version(&dep_key).await.is_some() {
            return Some(ancestor);
        }
    }
    None
}

/// The stored-records walk behind [`AssetManager::stored_dependency_state`]: iterative, with an
/// explicit stack, because a chain of stored values has no bounded depth.
pub(crate) async fn stored_dependency_walk<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    dep_key: &crate::metadata::DependencyKey,
    memo: &mut StoredWalkMemo,
) -> StoredDependencyState {
    // A record written before the root listing had one spelling may name it `-R-dir/`; walk and
    // register the canonical key, which is the one a later write refreshes.
    let dep_key = &dep_key.clone().canonical();
    if let Some(state) = memo.done.get(dep_key) {
        return state.clone();
    }
    let mut stack: Vec<StoredFrame> = Vec::new();
    match stored_leaf(manager, dep_key, memo).await {
        StoredLeaf::Final(state) => return state,
        StoredLeaf::Expand(frame) => {
            memo.on_path.insert(frame.key.clone());
            stack.push(frame);
        }
    }
    // The state of the frame just finished, owed to the record of its parent that reached it.
    let mut finished: Option<StoredDependencyState> = None;
    loop {
        let next_record = {
            let Some(top) = stack.last_mut() else {
                return StoredDependencyState::Unresolvable;
            };
            if let Some(state) = finished.take() {
                if let Some(record) = top.next.checked_sub(1).and_then(|i| top.records.get(i)) {
                    top.broken = stored_record_breaks(record, &state);
                }
            }
            if top.broken.is_some() || top.next >= top.records.len() {
                None
            } else {
                top.next += 1;
                Some(top.records[top.next - 1].clone())
            }
        };
        match next_record {
            Some(record) => {
                // A recorded unknown is compatible, and is not followed.
                if record.version.is_unknown() {
                    continue;
                }
                let record_key = record.key.clone().canonical();
                let state = match memo.done.get(&record_key) {
                    Some(state) => state.clone(),
                    None => match stored_leaf(manager, &record_key, memo).await {
                        StoredLeaf::Final(state) => state,
                        StoredLeaf::Expand(frame) => {
                            memo.on_path.insert(frame.key.clone());
                            stack.push(frame);
                            continue;
                        }
                    },
                };
                if let Some(top) = stack.last_mut() {
                    top.broken = stored_record_breaks(&record, &state);
                }
            }
            None => {
                let Some(frame) = stack.pop() else {
                    return StoredDependencyState::Unresolvable;
                };
                memo.on_path.remove(&frame.key);
                let state = match frame.broken {
                    Some(dependency) => StoredDependencyState::Stale {
                        version: frame.version,
                        dependency,
                    },
                    None => {
                        if memo.register {
                            let dm = manager.dependency_manager();
                            dm.observe_version(&frame.key, frame.version).await;
                            let expired = dm.load_from_records(&frame.key, &frame.records).await;
                            manager
                                .expire_dependencies_result(
                                    expired,
                                    ExpiryCause::Updated {
                                        version: frame.version,
                                    },
                                )
                                .await;
                        }
                        StoredDependencyState::Confirmed(frame.version)
                    }
                };
                memo.done.insert(frame.key, state.clone());
                if stack.is_empty() {
                    return state;
                }
                finished = Some(state);
            }
        }
    }
}

/// Register the version of `key`'s recipe (`None`: it has none) as the version of the
/// dependency key `-R-recipe/<key>`, and expire what recorded a different one
/// (`ExpiryCause::Updated`). Returns the version.
///
/// The one place a recipe version enters the dependency graph
/// (`specs/design/recipe-dependency-versions/`): the owner of a keyed asset calls it when it
/// resolves its recipe, the plan walk when a read is served by a recipe, and the listing refresh
/// after a write into the recipe's folder. A first registration expires only dependents whose
/// record contradicts it, as for any key (`DependencyManager::register_version`).
pub(crate) async fn register_recipe_version<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    key: &Key,
    recipe: Option<&Recipe>,
) -> Version {
    let version = crate::recipes::recipe_version(recipe);
    let expired = manager
        .dependency_manager()
        .register_version(&DependencyKey::from_recipe_key(key), version)
        .await;
    manager
        .expire_dependencies_result(expired, ExpiryCause::Updated { version })
        .await;
    // A running keyed asset that read another version of this recipe is not reached by the
    // cascade (its edge to the recipe is registered only when it completes): supersede it here
    // (`specs/design/cancel-superseded-evaluations/`).
    if let Some(asset) = manager.lookup_key_asset(key) {
        if asset.consumed_recipe_version().await.is_some_and(|read| read != version) {
            let via = DependencyKey::from_recipe_key(key);
            let reason = ExpiryReason::Direct {
                cause: ExpiryCause::Updated { version },
            };
            supersede_key_asset(manager, key, asset, &via, Some(version), reason).await;
        }
    }
    version
}

/// Re-resolve the recipe of every key under `dir` whose recipe version the dependency manager
/// holds, and register it with [`register_recipe_version`]: after a write into `dir` (a
/// `recipes.yaml`, a manifest) an edited or removed recipe expires what was computed from it.
///
/// Called by [`AssetManager::refresh_listing_version`] after the provider dropped its cache for
/// `dir`, so the new file is read. A provider error skips that key (reported on stderr): the
/// write it follows stands.
async fn refresh_recipe_versions<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    dir: &Key,
) {
    let keys = manager.dependency_manager().recipe_keys_under(dir).await;
    if keys.is_empty() {
        return;
    }
    let Ok(envref) = manager.try_get_envref() else {
        return;
    };
    let provider = envref.get_recipe_provider();
    for key in keys {
        match provider.recipe_opt(&key, envref.clone()).await {
            Ok(recipe) => {
                register_recipe_version(manager, &key, recipe.as_ref()).await;
            }
            Err(error) => eprintln!(
                "Recipe of {} could not be re-read after a write into {}: {}",
                key, dir, error
            ),
        }
    }
}

/// One key's own state, read from the dependency manager or its stored metadata.
async fn stored_leaf<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    key: &crate::metadata::DependencyKey,
    memo: &StoredWalkMemo,
) -> StoredLeaf {
    if let Some(version) = manager.dependency_manager().get_version(key).await {
        return StoredLeaf::Final(StoredDependencyState::Known(version));
    }
    if !key.is_store_resolvable() || memo.on_path.contains(key) {
        return StoredLeaf::Final(StoredDependencyState::Unresolvable);
    }
    if key.is_dir_key() || key.is_recipe_key() {
        // A listing or a recipe has no status and no records: its version is the answer.
        return match manager.dependency_version(key).await {
            Ok(version) if !version.is_unknown() => {
                if memo.register {
                    manager
                        .dependency_manager()
                        .observe_version(key, version)
                        .await;
                }
                StoredLeaf::Final(StoredDependencyState::Confirmed(version))
            }
            Ok(_) | Err(_) => StoredLeaf::Final(StoredDependencyState::Unresolvable),
        };
    }
    let Ok(Some(store_key)) = key.key() else {
        return StoredLeaf::Final(StoredDependencyState::Unresolvable);
    };
    let Ok(envref) = manager.try_get_envref() else {
        return StoredLeaf::Final(StoredDependencyState::Unresolvable);
    };
    let store = envref.get_async_store();
    let metadata = match store.get_metadata(&store_key).await {
        Ok(metadata) => metadata,
        Err(_) => return StoredLeaf::Final(StoredDependencyState::Unresolvable),
    };
    let Some(version) = metadata.version() else {
        return StoredLeaf::Final(StoredDependencyState::Unresolvable);
    };
    let status = metadata.status();
    if status == Status::Recipe {
        // A computed value removed with its version kept: dependents were built from that
        // version, so it vouches for them as it does on the fast track; it has nothing to recurse.
        return StoredLeaf::Final(StoredDependencyState::Confirmed(version));
    }
    if !AssetData::<E>::status_permits_reuse(status) {
        return StoredLeaf::Final(StoredDependencyState::Stale {
            version,
            dependency: key.clone(),
        });
    }
    StoredLeaf::Expand(StoredFrame {
        key: key.clone(),
        version,
        records: metadata.get_dependencies().to_vec(),
        next: 0,
        broken: None,
    })
}

/// The bytes and version an evaluation settled on, ready to be installed alongside its status.
struct PreparedVersion {
    /// The serialized value, when it serialized. Reused by the store write rather than recomputed.
    binary: Option<Arc<Vec<u8>>>,
    /// Content hash when the value serialized, a unique fallback when it did not.
    version: Version,
    /// Set when the fallback was taken, so the asset's log records that it fired.
    serialization_error: Option<Error>,
}

/// Where an evaluation's value came from. Decides both persistence and versioning.
///
/// This replaced a `delegated: bool`, which was already the discriminator for persistence and is
/// the same discriminator for versioning — and a bool cannot carry the delegate's version. Adding
/// a third origin is now a compile error at both decisions rather than a silent fallthrough.
#[derive(Debug, Clone, Copy)]
enum ValueOrigin {
    /// Produced by applying this asset's own recipe. The asset owns the value, so it owns the
    /// version: serialize once, hash the bytes, keep them for the store write.
    Computed,
    /// Handed over by the key's registered owner in pure-key delegation.
    ///
    /// Both assets resolve to the same key and are therefore one dependency-graph node, so they
    /// must report the same version — carried here verbatim rather than recomputed, since two
    /// serializations of the same value are not guaranteed to agree byte for byte. `None` when
    /// the owner had none.
    Delegated { version: Option<Version> },
}

pub(crate) struct RecipeEvaluation<V: ValueInterface> {
    /// The produced value.
    value: Arc<V>,
    /// Dependencies observed during this evaluation, to be merged into the asset's live metadata.
    ///
    /// Carried separately rather than baked into a cloned metadata record: the service-message
    /// loop writes progress and log entries to the asset's metadata *concurrently* with
    /// evaluation, so installing a snapshot taken mid-evaluation silently discards them.
    dependencies: Vec<DependencyRecord>,
    origin: ValueOrigin,
}

/// How the race inside a run ended: the evaluation finished, another party finished the asset
/// first, or cancellation was requested while the evaluation was still running.
enum RunOutcome<V: ValueInterface> {
    Computed(Result<RecipeEvaluation<V>, Error>),
    FinishedElsewhere(Result<(), Error>),
    CancelRequested,
}

/// Weak handle that preserves an asset id without keeping its data alive.
pub struct WeakAssetRef<E: Environment> {
    id: u64,
    /// Weak pointer to the shared asset record.
    pub data: Weak<RwLock<AssetData<E>>>,
}

impl<E: Environment> Clone for AssetRef<E> {
    fn clone(&self) -> Self {
        AssetRef {
            id: self.id,
            data: self.data.clone(),
        }
    }
}

impl<E: Environment> Clone for WeakAssetRef<E> {
    fn clone(&self) -> Self {
        WeakAssetRef {
            id: self.id,
            data: self.data.clone(),
        }
    }
}

/// Upserts `dependencies` into `metadata`, linearly: one index for the whole batch.
///
/// Legacy metadata other than `null` cannot hold records, and is left as it is, as
/// `Metadata::add_dependency` leaves it.
fn merge_dependencies(metadata: &mut Metadata, dependencies: Vec<DependencyRecord>) {
    match metadata {
        Metadata::MetadataRecord(record) => record.merge_dependencies(dependencies),
        Metadata::LegacyMetadata(_) => {
            for dependency in dependencies {
                let _ = metadata.add_dependency(dependency);
            }
        }
    }
}

impl<E: Environment> AssetRef<E> {
    /// Enter the canonical dependency-waiting status for this asset.
    ///
    /// This is scheduler-local lifecycle bookkeeping only: dependency facts are
    /// recorded in metadata and the `DependencyManager`.
    /// Appends entries to this asset's metadata log **without** saving the metadata.
    ///
    /// For records known before evaluation starts — the plan's planning diagnostics. A
    /// [`crate::context::Context`] log message is persisted at once (`LogMessage` saves the
    /// metadata), which for a keyed asset leaves a metadata-only store entry mid-evaluation; these
    /// lines need no save of their own and are written with the asset's ordinary save.
    pub(crate) async fn append_log_entries(
        &self,
        entries: impl IntoIterator<Item = LogEntry>,
    ) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        for entry in entries {
            lock.metadata.add_log_entry(entry)?;
        }
        Ok(())
    }

    pub(crate) async fn enter_dependencies(&self, dependency: &AssetRef<E>) -> Result<(), Error> {
        // Named by key or query, never by runtime id, which means nothing in a persisted log.
        // Read before taking this asset's lock: holding one `data` lock while waiting for another
        // is how lock-order inversions start.
        let dependency_name = {
            let dep = dependency.data.read().await;
            match dep.provenance_key() {
                Some(key) => key.to_string(),
                None => dep.expiry_subject(),
            }
        };
        let mut lock = self.data.write().await;
        if lock.status.is_finished() {
            return Ok(());
        }
        lock.set_status(Status::Dependencies)?;
        let _ = lock.metadata.add_log_entry(LogEntry::info(format!(
            "Waiting for dependency {}",
            dependency_name
        )));
        let _ = lock
            .notification_tx
            .send(AssetNotificationMessage::StatusChanged(
                Status::Dependencies,
            ));
        Ok(())
    }

    /// The error with which this asset's wait for a cancelled `dependency` ends: the cancellation
    /// the dependency recorded, passed on unchanged so its `query` keeps naming the root cause,
    /// or one built for the dependency when it recorded none. Unless this asset's own cancel was
    /// requested, a warning naming the dependency and the root cause goes into its log.
    pub(crate) async fn cancelled_dependency_cause(&self, dependency: &AssetRef<E>) -> Error {
        let cause = match dependency.stored_error().await {
            Some(cause) if cause.is_cancelled() => cause,
            Some(_) | None => {
                let dep = dependency.data.read().await;
                dep.identify_in_error(Error::cancelled(format!(
                    "Dependency {} was cancelled",
                    dep.expiry_subject()
                )))
            }
        };
        if !self.is_cancelled().await {
            let dependency_name = dependency.expiry_subject().await;
            let root = cause.query.clone().unwrap_or_else(|| cause.message.clone());
            let mut lock = self.data.write().await;
            let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                "Dependency {} was cancelled; root cause: {}",
                dependency_name, root
            )));
        }
        cause
    }

    /// Leave `Status::Dependencies` and resume this asset as `Processing`.
    ///
    /// Counterpart of [`enter_dependencies`](Self::enter_dependencies) for the inline
    /// wait path (truthful status flow `Processing → Dependencies → Processing`).
    pub(crate) async fn leave_dependencies_and_resume(&self) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        if lock.status == Status::Dependencies {
            lock.set_status(Status::Processing)?;
            let _ = lock
                .notification_tx
                .send(AssetNotificationMessage::StatusChanged(Status::Processing));
        }
        Ok(())
    }

    /// This asset's subject in messages: its key, else its query — never the runtime id.
    /// Takes and releases this asset's read lock; hold no other asset's lock across it.
    pub(crate) async fn expiry_subject(&self) -> String {
        self.data.read().await.expiry_subject()
    }

    /// Record that this asset consumed a dependency whose value had expired *mid-execution*.
    ///
    /// Execution-time expiry policy (see `AssetManager::wait_for_dependency`): the dependency
    /// is NOT recomputed here (that risks unbounded re-execution when its freshness window is
    /// shorter than this asset's evaluation time). The stale value is used and this flag is
    /// set so that, at completion, the asset is labeled `Expired` and recomputed on next
    /// access (staleness propagation). A warning is logged now for timing diagnostics.
    ///
    /// The dependency is recorded by key, or by query when it has none — never by runtime asset
    /// id — and the first one wins: it becomes the `dependency` of this asset's
    /// `Direct { StaleDependency }` expiry reason at finalization.
    pub(crate) async fn note_expired_dependency(
        &self,
        dependency: &AssetRef<E>,
    ) -> Result<(), Error> {
        // Read before taking this asset's lock: the two are different assets, and holding one
        // `data` lock while waiting for another is how lock-order inversions start.
        let dependency_key = {
            let dep = dependency.data.read().await;
            dep.provenance_key()
                .unwrap_or_else(|| DependencyKey::new(dep.expiry_subject()))
        };
        self.data
            .write()
            .await
            .note_stale_dependency(dependency_key);
        Ok(())
    }

    /// Record a direct dependency on another asset in metadata and the dependency manager.
    ///
    /// **Assets that share a key are one dependency-graph node**, and a node has no edge to
    /// itself: `DependencyKey` is the node identity, so when this asset and `dependency` are the
    /// same node there is nothing to record and this is a no-op. That is the *hand-off* case —
    /// an asset holding a keyed recipe it does not own waits for the key's registered owner (see
    /// [`Self::evaluate_recipe`]) — and recording it would be wrong twice over: the metadata
    /// record replays as a self-edge through `DependencyManager::load_from_records` on every
    /// reload, and `would_create_cycle` correctly reports the self-edge, which used to make the
    /// delegation branch fail unconditionally (`ASSET-KEYED-DELEGATION-ALWAYS-CYCLES`).
    ///
    /// Node identity for that test is taken from [`Self::bound_key_candidate`] — the key each
    /// asset was *constructed* with — and only falls back to the recipe. `AssetData::recipe` is
    /// mutable: provider resolution replaces it mid-evaluation, so an owner whose recipe resolved
    /// to a pure-key alias `L` would otherwise look like a different node than the delegate still
    /// holding `K`, and the edge `K -> L` would be recorded carrying the *owner's* version, which
    /// is a version for `K`. `DependencyManager::add_dependency` compares that against `L`'s and
    /// can expire `K` outright when they differ.
    pub(crate) async fn record_dependency_on_asset(
        &self,
        dependency: &AssetRef<E>,
    ) -> Result<(), Error> {
        // Immutable identity first: this is the authoritative same-node test.
        let bound_node = self.bound_key_candidate().await;
        if bound_node.is_some() && bound_node == dependency.bound_key_candidate().await {
            return Ok(());
        }
        let dep_key = {
            let dep_lock = dependency.data.read().await;
            if let Ok(Some(key)) = dep_lock.recipe.key() {
                DependencyKey::from(&key)
            } else if let Some(query) = dep_lock.query.as_ref().as_ref() {
                DependencyKey::from(query)
            } else {
                return Ok(());
            }
        };
        let current_dep_key = {
            let lock = self.data.read().await;
            lock.recipe
                .key()
                .ok()
                .flatten()
                .map(|key| DependencyKey::from(&key))
        };
        // Recipe-derived fallback, for assets built from a recipe that carries no pure query and
        // therefore has no bound key candidate. Same rule, weaker evidence.
        if current_dep_key.as_ref() == Some(&dep_key) {
            return Ok(());
        }
        let version = {
            let dep_lock = dependency.data.read().await;
            dep_lock.metadata.version()
        };
        let envref = self.try_get_envref().await?;
        let manager = envref.get_asset_manager();
        let version = version
            .or(manager.dependency_manager().get_version(&dep_key).await)
            .unwrap_or_else(Version::unknown);

        {
            let mut lock = self.data.write().await;
            lock.note_consumed(DependencyRecord::new(dep_key.clone(), version));
            if let Some(existing) = lock
                .metadata
                .get_dependencies()
                .iter()
                .find(|d| d.key == dep_key)
            {
                // Keep a concrete version if we have one; Version(0) is
                // DependencyManager's "unknown" sentinel and should not
                // downgrade a better record.
                if existing.version.is_unknown() || !version.is_unknown() {
                    let _ = lock
                        .metadata
                        .add_dependency(DependencyRecord::new(dep_key.clone(), version));
                }
            } else {
                let _ = lock
                    .metadata
                    .add_dependency(DependencyRecord::new(dep_key.clone(), version));
            }
        }

        if let Some(current_dep_key) = current_dep_key {
            if manager
                .dependency_manager()
                .would_create_cycle(&current_dep_key, &dep_key)
                .await
            {
                return Err(Error::dependency_cycle(&current_dep_key));
            }
            // Passing Version::unknown() is intentional: dependency-manager
            // semantics still register the edge but skip stale-version checks
            // because no concrete dependency version is available yet.
            if let Ok(expired) = manager
                .dependency_manager()
                .add_dependency(&current_dep_key, &dep_key, version)
                .await
            {
                // `add_dependency` records and never expires (the set is always empty); the
                // cause is nominal, so that every call site passes one.
                manager
                    .expire_dependencies_result(
                        expired,
                        ExpiryCause::Updated {
                            version: Version::unknown(),
                        },
                    )
                    .await;
            }
            // Stale at birth: the dependency changed after this asset read it and before the
            // edge existed, so the cascade of that change could not reach this asset. It is
            // still evaluating, so it is not expired from under itself: it takes the
            // stale-dependency route and finishes `Expired` with `StaleDependency`, to be
            // recomputed on next access. An unknown version on either side is no evidence.
            if let Some(current) = manager.dependency_manager().get_version(&dep_key).await {
                if !version.is_unknown() && !current.is_unknown() && current != version {
                    self.note_expired_dependency(dependency).await?;
                }
            }
        }
        Ok(())
    }

    /// Returns true if asset is finished and can't receive/process more messages
    /// Used by: `process_service_messages` in this module.
    async fn is_finished(&self) -> bool {
        let lock = self.data.read().await;
        lock.status.is_finished()
    }

    /// Leaves a finished run's progress drawable: started progress becomes done, progress that
    /// never started stays absent, secondary progress is cleared. See `ASSETS.md` §Progress after
    /// completion.
    ///
    /// Called by `run_with_future` / `run_with_future_inline` **after** the service loop has
    /// drained, so every progress update the command sent has been applied first and the result
    /// does not depend on scheduling. Persisted like the loop's own progress updates, so a stored
    /// keyed asset does not keep an unfinished entry.
    async fn finalize_primary_progress(&self) {
        let started = {
            let mut lock = self.data.write().await;
            let last = lock.metadata.primary_progress();
            let started = !(last.is_off() && lock.metadata.secondary_progress().is_off());
            lock.metadata.remove_progress();
            if let Some(entry) = finished_progress(&last) {
                lock.metadata.set_primary_progress(&entry);
            }
            lock.progress_finalized = true;
            started
        };
        // Progress that never started changes nothing, so nothing is written: a keyed value that
        // was never persisted (non-serializable, `stored: false`) must not gain a metadata-only
        // entry here. Started progress was already written by the service loop.
        if !started {
            return;
        }
        if let Err(e) = self.save_metadata_to_store().await {
            eprintln!(
                "Could not persist finalized progress of asset {}: {}",
                self.id(),
                e
            );
        }
    }

    /// Create a new asset reference from asset data.
    pub(crate) fn new(data: AssetData<E>) -> Self {
        AssetRef {
            id: data.id(),
            data: Arc::new(RwLock::new(data)),
        }
    }

    /// Create a new asset reference from a recipe.
    ///
    /// `key` carries the same meaning as in [`AssetData::new`]: `Some` makes this a
    /// [keyed asset](crate::assets#keyed-assets-storing-and-persistence), `None` does not.
    pub(crate) fn new_from_recipe(
        id: u64,
        recipe: Recipe,
        key: Option<Key>,
        envref: EnvRef<E>,
    ) -> Self {
        AssetRef {
            id,
            data: Arc::new(RwLock::new(AssetData::new(id, recipe, key, envref))),
        }
    }

    /// Creates a temporary asset reference — not keyed, so never stored (see
    /// [`AssetData::new_temporary`]).
    /// This spawns the event processing loop immediately.
    pub fn new_temporary(envref: EnvRef<E>) -> Self {
        let data = AssetData::new_temporary(envref);
        #[cfg(not(target_arch = "wasm32"))]
        let (service_rx, notification_tx) = (data.service_rx.clone(), data.notification_tx.clone());
        let assetref = data.to_ref();
        // Native/queued mode runs the service-message loop in a background task. On wasm
        // (immediate mode) there is no runtime; the inline run path drives the psm loop itself.
        //
        // The loop holds the asset weakly. Nothing ends a temporary asset's run with
        // `JobFinishing`, so a strong loop would keep the asset — and the task — alive forever;
        // this one ends when the asset is gone and its senders with it (`recv` yields `None`).
        #[cfg(not(target_arch = "wasm32"))]
        {
            let weak = assetref.downgrade();
            tokio::spawn(async move {
                let mut rx = service_rx.lock().await;
                while let Some(msg) = rx.recv().await {
                    let Some(asset) = weak.upgrade() else {
                        return;
                    };
                    match asset.handle_service_message(msg, &notification_tx).await {
                        Ok(false) => {}
                        Ok(true) | Err(_) => return,
                    }
                }
            });
        }
        assetref
    }

    /// A finished keyed asset holding `state`, for an [`AssetManager`] installing a supplied value
    /// (`set_state`), including one that cannot be serialized.
    ///
    /// `status` must be one a write produces: `Source`, `Override`, `Expired` or `Error`; any
    /// other is `ErrorType::General` naming the status. The state's metadata gets `key` and `status`; the
    /// value is shared, not copied. No service loop is started and nothing is written to the
    /// store: persisting, publishing the version and, for `Expired`, recording the reason
    /// (`AssetManager::record_expiry`) stay with the caller.
    pub fn new_installed(
        id: u64,
        key: Key,
        state: State<E::Value>,
        status: Status,
        envref: EnvRef<E>,
    ) -> Result<Self, Error> {
        match status {
            Status::Source | Status::Override | Status::Expired | Status::Error => {}
            Status::None
            | Status::Directory
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Storing
            | Status::Ready
            | Status::Cancelled
            | Status::Volatile => {
                return Err(Error::general_error(format!(
                    "new_installed: status {status:?} is not a written status"
                )));
            }
        }
        let mut metadata = state.metadata.as_ref().clone();
        // A keyed asset's metadata names its key, as `new_ext` projects it; a supplied state
        // usually has none.
        metadata.with_key(key.clone())?;
        metadata.set_status(status)?;
        let recipe: Recipe = (&key).into();
        let mut asset_data = AssetData::new_ext(id, recipe, State::new(), Some(key), envref);
        asset_data.data = Some(state.data_unchecked().clone());
        asset_data.metadata = metadata;
        asset_data.status = status;
        asset_data.binary = None;
        Ok(asset_data.to_ref())
    }

    /// Returns the runtime-unique asset id assigned by its manager.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The query this asset was created from, if any. Used for schedule-time
    /// classification of a non-keyed (expression) dependent.
    pub(crate) async fn query(&self) -> Option<Query> {
        let lock = self.data.read().await;
        (*lock.query).clone()
    }

    /// Returns the key identity captured when this asset was constructed.
    ///
    /// Provider resolution may replace [`AssetData::recipe`] while the asset is being
    /// evaluated, so ownership checks must use this immutable source identity instead.
    pub(crate) async fn bound_key_candidate(&self) -> Option<Key> {
        self.query().await.and_then(|query| query.key())
    }

    /// Returns the immutable key owned by this asset manager entry, if this asset is keyed.
    ///
    /// Provider evaluation replaces the mutable recipe, so ownership cannot be inferred from
    /// `AssetData::recipe` alone. The recipe identity remains a consistency check, while the
    /// manager registration distinguishes a keyed asset from an ad-hoc query whose resource
    /// prefix happens to look like a key.
    ///
    /// **An uncached keyed asset answers too.** `cached: false` means the manager does not
    /// register the asset for reuse — it never means the asset stops being the key's node in the
    /// dependency graph. Such an asset has no registered owner by design, so registration cannot
    /// be the test for it; it answers `Some` when it was constructed for this key
    /// (`AssetData::key`), is not volatile, its recipe targets the key and declares
    /// `cached: false`, and **no other asset is registered** for the key. A registered owner, when
    /// there is one, stays the only answer — which keeps a delegating asset (keyed, not the owner)
    /// answering `None`.
    pub(crate) async fn bound_owner_key(&self) -> Result<Option<Key>, Error> {
        let Some(candidate) = self.bound_key_candidate().await else {
            return Ok(None);
        };

        let (recipe, constructed_key, is_volatile) = {
            let lock = self.data.read().await;
            (
                lock.recipe.clone(),
                lock.key.clone(),
                lock.is_volatile || lock.status == Status::Volatile,
            )
        };
        let recipe_identity = match recipe.store_to_key()? {
            Some(key) => Some(key),
            None => recipe.key()?,
        };
        if recipe_identity.as_ref() != Some(&candidate) {
            return Ok(None);
        }

        let manager = self.try_get_envref().await?.get_asset_manager();
        match manager.owned_key_asset(&candidate).await {
            Some(owner) => Ok((owner.id() == self.id()).then_some(candidate)),
            None => {
                let unregistered_node = !recipe
                    .effective_cache_strategy(manager.recipe_cache_strategy())
                    .keeps_result()
                    && constructed_key.as_ref() == Some(&candidate)
                    && !is_volatile;
                Ok(unregistered_node.then_some(candidate))
            }
        }
    }

    /// The key this asset is associated with, or `None` when it is not a
    /// [**keyed asset**](crate::assets#keyed-assets-storing-and-persistence).
    ///
    /// This is the recorded answer, set at construction — not a derivation from the recipe, which
    /// provider resolution may replace mid-evaluation.
    ///
    /// What the answer implies:
    ///
    /// - `Some(key)` — the asset may be written to the store under `key`, and may be loaded back
    ///   on a later run unless something made this evaluation unreproducible: a payload (see
    ///   [`Self::payload_required`]), a supplied initial state, or volatility. A volatile keyed
    ///   asset *is* stored; it is simply written with a status that fast-track loading refuses.
    /// - `None` — never stored, never loadable, never in the manager's key or query maps, and so
    ///   never handed to a second caller.
    ///
    /// It says nothing about whether the manager *registered* this asset as the owner of that key.
    /// That is a separate, manager-owned caching decision; a keyed asset writing while not the
    /// registered owner records a warning in its metadata rather than failing
    /// (`ASSET-REGISTRATION-OWNERSHIP-CONTRACT`).
    pub async fn key(&self) -> Option<Key> {
        self.data.read().await.key.clone()
    }

    /// How this asset was created, as far as caching goes: its recipe's `cached` strategy, else
    /// the manager's default for its kind — `recipe_cache_strategy` for a keyed asset,
    /// `query_cache_strategy` for a non-keyed one.
    ///
    /// A non-keyed dependency the manager constructs (a predecessor boundary, a link, a
    /// `context.evaluate`) has its creator's strategy written into its recipe, so a boundary
    /// follows the asset that created it. The strategy decides what this asset registers for
    /// reuse — its result and the intermediates it creates — and never changes a value. See
    /// [`crate::cache_strategy`].
    pub async fn cache_strategy(&self) -> CacheStrategy {
        let (explicit, keyed) = {
            let lock = self.data.read().await;
            (lock.recipe.cached, lock.key.is_some())
        };
        match explicit {
            Some(strategy) => strategy,
            None => {
                let manager = self.get_envref().await.get_asset_manager();
                if keyed {
                    manager.recipe_cache_strategy()
                } else {
                    manager.query_cache_strategy()
                }
            }
        }
    }

    /// Whether this asset's plan required an evaluation payload.
    ///
    /// Recorded during evaluation by [`Context::set_payload_required`](crate::context::Context::set_payload_required)
    /// and read back from metadata, so there is one source of truth rather than a field here and a
    /// copy in metadata. A `Required` result means the value could not have been produced without
    /// a payload, which is why such an asset is never cached, shared, or persisted as loadable.
    pub async fn payload_required(&self) -> PayloadRequirement {
        self.data.read().await.metadata.payload_required()
    }

    /// Create a weak reference to this asset.
    pub fn downgrade(&self) -> WeakAssetRef<E> {
        WeakAssetRef {
            id: self.id,
            data: Arc::downgrade(&self.data),
        }
    }

    /// Returns the environment associated with this asset.
    ///
    /// # Panics
    ///
    /// When the environment was dropped; see [`AssetData::get_envref`]. Use
    /// [`Self::try_get_envref`] where the asset may outlive it.
    pub async fn get_envref(&self) -> EnvRef<E> {
        let lock = self.data.read().await;
        lock.get_envref()
    }

    /// Returns the environment associated with this asset, or an error once it was dropped.
    pub async fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        let lock = self.data.read().await;
        lock.try_get_envref()
    }

    /// Try to load this asset from the store ([`AssetData::try_fast_track`]) and apply any
    /// outside change the load found ([`AssetManager::apply_external_change`]).
    ///
    /// This is how a manager fast-tracks. `try_fast_track` runs under the `data` write lock,
    /// while applying a change takes `key_mutation_lock`, which keyed mutations (`remove`,
    /// `expire`, …) take *before* asset locks; so the change is applied here, after the lock is
    /// dropped, and before this returns — in particular before a refused fast track (`false`)
    /// submits a recomputation. A failure to apply is reported on stderr and does not fail the
    /// load.
    pub async fn fast_track(&self) -> Result<bool, Error> {
        let (result, pending, envref) = {
            let mut lock = self.data.write().await;
            let result = lock.try_fast_track().await;
            (result, lock.pending_external_change.take(), lock.try_get_envref()?)
        };
        if let Some(pending) = pending {
            let manager = envref.get_asset_manager();
            if let Err(e) = manager
                .apply_external_change(
                    &pending.key,
                    &pending.recorded,
                    pending.actual,
                    pending.action,
                )
                .await
            {
                eprintln!(
                    "Could not apply the outside change of {}: {}",
                    pending.key, e
                );
            }
        }
        result
    }

    /// The evaluation session this asset belongs to, if that session is still alive.
    pub(crate) async fn evaluation_session(&self) -> Option<EvaluationSessionRef<E>> {
        self.data.read().await.evaluation_session.upgrade()
    }

    /// Schedules this asset into `session`, unless it already belongs to a live session or its
    /// evaluation has started: an asset being evaluated for another session is joined, not
    /// restarted (rule 5 of the evaluation session). A manager calls this before the asset can
    /// start, so that the run, and every dependency it resolves, belongs to `session`.
    pub(crate) async fn adopt_evaluation_session(&self, session: &EvaluationSessionRef<E>) {
        let mut lock = self.data.write().await;
        if lock.evaluation_session.upgrade().is_some() {
            return;
        }
        let pre_run = match lock.status {
            Status::None | Status::Recipe | Status::Submitted => true,
            Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Error
            | Status::Cancelled
            | Status::Source
            | Status::Override
            | Status::Volatile
            | Status::Directory => false,
        };
        if pre_run {
            lock.evaluation_session = std::sync::Arc::downgrade(session);
        }
    }

    /// The live session of this asset, or a new one recorded on it: a run that starts without a
    /// session begins one (rule 1 of the evaluation session).
    pub(crate) async fn evaluation_session_or_begin(&self) -> EvaluationSessionRef<E> {
        let mut lock = self.data.write().await;
        if let Some(session) = lock.evaluation_session.upgrade() {
            return session;
        }
        let session = EvaluationSession::new();
        lock.evaluation_session = std::sync::Arc::downgrade(&session);
        session
    }

    /// Creates the execution context used by the interpreter and commands.
    ///
    /// The context refers back to this asset and exposes its environment services.
    pub async fn create_context(&self) -> Context<E> {
        let (is_volatile, payload_path) = {
            let lock = self.data.read().await;
            (lock.is_volatile, lock.payload_path.clone())
        };
        let context = Context::new(self.clone(), is_volatile).await;
        context.seed_payload_path(payload_path).await;
        context
    }

    /// Records the chain of payload-evaluated queries leading to this asset, so that the
    /// context created for it can continue cycle detection down the evaluation path.
    ///
    /// Contract for an [`AssetManager`] implementation: call it on an asset the manager has just
    /// constructed for a payload-evaluated query, *before* [`Self::run`] / [`Self::run_inline`],
    /// passing the path of the asset that requested it. Later calls replace the path.
    pub async fn set_payload_path(&self, path: Vec<Query>) {
        let mut lock = self.data.write().await;
        lock.payload_path = path;
    }

    /// Estimate the volatility before execution.
    /// Used e.g. by: `evaluate` in this module
    ///
    /// This is the plan-time estimate only. The run can still make the asset volatile, through
    /// `Context::set_volatile` (a volatile dependency, or the command's own decision); see
    /// `specs/design/runtime-volatility/`.
    async fn resolve_volatility_before_evaluation(&self) {
        let mut lock = self.data.write().await;
        let resolved =
            lock.is_volatile || lock.recipe.volatile || lock.recipe.expires.is_volatile();
        lock.is_volatile = resolved;
        if resolved {
            let metadata = &mut lock.metadata;
            let _ = metadata.set_volatile();
        }
    }

    /// The version to register when this asset enters the dependency graph, assigning a
    /// time-based one first if it has none.
    ///
    /// The last-resort net under the routes that can reach the graph without a version — a
    /// serialization that failed, a `Metadata::LegacyMetadata` record, stored metadata written
    /// before versions existed. It writes the assigned version back into the asset's metadata, so
    /// the asset and the manager cannot disagree, and records that it fired.
    ///
    /// **It is not a universal funnel**, and the doc comment says so because the design once
    /// claimed otherwise: four of the five `register_version` call sites are elsewhere, and
    /// `try_fast_track` never calls `track_asset` at all. This covers the evaluation and
    /// `set_state` paths.
    ///
    /// **It does not re-persist.** An asset reaching this net left no durable trace, so it cannot
    /// be shown to reconstruct identically and its dependents *should* expire on restart.
    ///
    /// Returns `Version::unknown()` for a non-keyed or volatile asset, neither of which is a
    /// graph node.
    pub(crate) async fn version_for_tracking(&self) -> Version {
        let mut lock = self.data.write().await;
        if let Some(version) = lock.metadata.version() {
            return version;
        }
        if lock.is_volatile || lock.key.is_none() {
            return Version::unknown();
        }
        let version = Version::new_unique();
        if let Err(e) = lock.metadata.set_version(Some(version)) {
            let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                "Failed to record a fallback version on asset {}: {}",
                self.id(),
                e,
            )));
            return Version::unknown();
        }
        // A net that fires silently is a bug detector switched off: a broken primary path would
        // keep working while content-stable assets quietly became permanent cascade sources.
        let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
            "Asset {} entered the dependency graph without a version; assigned a unique fallback. \
             It is not persisted, so this asset's dependents expire on restart.",
            self.id(),
        )));
        version
    }

    /// Serialize the finalized value once and derive its version — **before** the status
    /// transition, so both can be installed in the same write transaction.
    ///
    /// Assigning after the status is set does not work: `try_to_set_ready` marks the asset `Ready`
    /// while its value is already present, so `poll_state` starts answering the moment that write
    /// lock drops, and both `AssetRef::get` and `AssetManager::wait_for_dependency` re-poll at the
    /// top of their loops on *any* wake-up — including the log and progress messages the service
    /// loop is sending concurrently. An observer could therefore read the asset between the status
    /// change and the version, which for a delegate means handing on `None`.
    ///
    /// A no-op for a non-keyed or volatile asset: neither is a dependency-graph node, so neither
    /// needs a version, and serializing every query result would cost the commonest path in the
    /// system.
    ///
    /// Infallible. A value that cannot be serialized takes a time-based version rather than
    /// failing an evaluation that has already produced a correct result — the same fallback
    /// `set_state` uses.
    async fn prepare_version(&self, origin: ValueOrigin) -> Option<PreparedVersion> {
        let state = {
            let lock = self.data.read().await;
            if lock.is_volatile || lock.key.is_none() {
                return None;
            }
            match origin {
                // A delegating asset takes the delegate's version verbatim and never serializes:
                // the value belongs to the key's registered owner, which versioned it already.
                ValueOrigin::Delegated { version } => {
                    return version.map(|version| PreparedVersion {
                        binary: None,
                        version,
                        serialization_error: None,
                    });
                }
                ValueOrigin::Computed => {}
            }
            // Not `poll_state`: the status is deliberately not final yet, so the read gate has
            // nothing meaningful to say. This is the same "persisting is not a read" rule
            // `binary_unchecked` and `serialize_to_binary` already follow.
            lock.exposed_value_state()?
        };

        match state.as_bytes() {
            Ok(bytes) => Some(PreparedVersion {
                version: Version::from_content(&bytes),
                binary: Some(Arc::new(bytes)),
                serialization_error: None,
            }),
            Err(e) => Some(PreparedVersion {
                binary: None,
                // `new_unique`, not a bare timestamp: two assets finalized in the same clock tick
                // must not share a version.
                version: Version::new_unique(),
                serialization_error: Some(e),
            }),
        }
    }

    /// Manages asset expiration timing and expiration state transitions.
    /// Labels asset as Ready or Volatile when it has data, Error otherwise.
    /// Used by: `finish_run_with_result` in this module.
    async fn try_to_set_ready(&self) -> bool {
        self.finalize_status_with_version(None).await
    }

    /// [`Self::try_to_set_ready`], additionally installing a prepared version and its bytes in the
    /// **same** write transaction as the status change.
    ///
    /// One transaction is the point: it is what makes "the version is available as soon as the
    /// asset is readable" an invariant of the code rather than of a comment, since no observer can
    /// see the asset between the two.
    ///
    /// Returns whether it finalized. Only an in-flight asset is finalized: one that a replacement
    /// or a cancel already finished keeps its status, and the caller discards its result.
    async fn finalize_status_with_version(&self, prepared: Option<PreparedVersion>) -> bool {
        eprintln!(
            "Trying to set asset {} to ready - status {:?}",
            self.id(),
            self.status().await
        );
        let mut lock = self.data.write().await;
        if !is_in_flight(lock.status) {
            return false;
        }
        // The run finished, so a cancel it overtook is dropped (D6) — under the same lock as the
        // status change, so no observer sees a finished asset with a pending request.
        lock.cancellation.clear();
        if let Some(prepared) = prepared {
            if let Err(e) = lock.metadata.set_version(Some(prepared.version)) {
                let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                    "Failed to record version on asset {}: {}",
                    self.id(),
                    e,
                )));
            }
            if let Some(binary) = prepared.binary {
                // Keep the bytes the version was computed from, so `save_to_store` writes exactly
                // those rather than serializing a second time. A value whose encoding is not
                // byte-deterministic would otherwise carry a version describing bytes the store
                // does not hold.
                lock.binary = Some(binary);
            }
            if let Some(e) = prepared.serialization_error {
                // The net firing silently would be a bug detector switched off: a broken primary
                // path would keep working while content-stable assets quietly became permanent
                // cascade sources. Written under this lock, never through the service channel,
                // which would persist the metadata.
                let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                    "Asset {} could not be serialized ({}); assigned a unique fallback version. \
                     Its dependents are invalidated on every recomputation.",
                    self.id(),
                    e,
                )));
            }
        }
        if lock.data.is_some() {
            let metadata_expires = lock.metadata.expires();
            let should_be_volatile = lock.is_volatile || metadata_expires.is_volatile();
            if should_be_volatile {
                lock.is_volatile = true;
                lock.status = Status::Volatile;
                if let Err(e) = lock.metadata.set_volatile() {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                        "Failed to set volatile metadata on asset {}: {}",
                        self.id(),
                        e,
                    )));
                }
                lock.expiration_time = lock.metadata.expiration_time();
            } else if let Some(dependency) = lock.stale_dependency.clone() {
                // A dependency expired mid-execution and its stale value was used rather than
                // recomputed (see `AssetManager::wait_for_dependency`, which sets the flag to
                // avoid an unbounded recompute loop). The result is correct but must not be
                // cached, so it is `Expired` from birth.
                //
                // Deciding it *here* is the point. The rule used to run in
                // `finish_run_with_result`, after this asset had already been written to the
                // store as `Ready`, and nothing wrote again — so the store kept `Ready` while
                // memory held `Expired` (`ASSET-STALE-DEPENDENCY-PERSISTED-AS-READY`). The
                // manager is the authority on status; the store must be able to follow it.
                //
                // `set_status`, not a bare field write: it updates `self.status` *and* the
                // metadata, and the metadata is what `save_to_store` persists.
                if let Err(e) = lock.set_status(Status::Expired) {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                        "Failed to set expired status in metadata on asset {}: {}",
                        self.id(),
                        e,
                    )));
                }
                // The reason, under this same lock and after `set_status` (which clears a reason
                // on any other status), so the record `save_to_store` persists carries both.
                lock.record_expiry(&ExpiryReason::Direct {
                    cause: ExpiryCause::StaleDependency { dependency },
                });
                // Mirrors the `Ready` arm: `finish_run_with_result` reads what these set when it
                // decides whether to schedule expiration.
                if let Err(e) = lock.metadata.set_expiration_time_from(&metadata_expires) {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                        "Failed to set expiration metadata on asset {}: {}",
                        self.id(),
                        e,
                    )));
                }
                lock.expiration_time = lock.metadata.expiration_time();
            } else {
                lock.status = Status::Ready;
                if let Err(e) = lock.metadata.set_status(Status::Ready) {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                        "Failed to set ready status in metadata on asset {}: {}",
                        self.id(),
                        e,
                    )));
                }
                if let Err(e) = lock.metadata.set_expiration_time_from(&metadata_expires) {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                        "Failed to set expiration metadata on asset {}: {}",
                        self.id(),
                        e,
                    )));
                }
                lock.expiration_time = lock.metadata.expiration_time();
            }
        } else {
            lock.status = Status::Error;
            let e = Error::unexpected_error(format!(
                "Asset evaluation finished ({:?} status) but no data available",
                lock.status
            ));
            // `with_error` sets the metadata's status, `is_error` and `error_data` with the log
            // entry; a bare error log entry no longer changes the status.
            lock.metadata.with_error(e);
        }
        true
    }

    /// Returns a human-readable description of this runtime asset.
    pub async fn asset_reference(&self) -> String {
        let lock = self.data.read().await;
        lock.asset_reference()
    }

    /// Returns the asset information derived from metadata and its recipe — the summary a client
    /// is given to describe this asset.
    ///
    /// Among the facts it carries are the two that answer "what *is* this asset":
    ///
    /// - [`AssetInfo::key`](crate::metadata::AssetInfo::key) — set when this is a
    ///   [keyed asset](crate::assets#keyed-assets-storing-and-persistence), so a client can tell a
    ///   stored, addressable asset from a query result that only exists in this process;
    /// - [`AssetInfo::payload_required`](crate::metadata::AssetInfo::payload_required) — whether
    ///   the plan needed an evaluation payload, which is also recorded when the evaluation was
    ///   *refused* for want of one, so a client can tell "needs a payload" from "failed".
    ///
    /// Both come from metadata rather than from a second copy held here, so they cannot drift from
    /// what a stored asset carries.
    pub async fn get_asset_info(&self) -> Result<AssetInfo, Error> {
        let lock = self.data.read().await;
        lock.get_asset_info()
    }

    /// Returns a snapshot of the asset metadata.
    pub async fn get_metadata(&self) -> Result<Metadata, Error> {
        let lock = self.data.read().await;
        Ok(lock.metadata.clone())
    }

    /// The error this asset failed with, if it holds one.
    ///
    /// Used to chain a dependency's cause into its dependent, so an evaluation boundary does not
    /// swallow the diagnosis.
    pub(crate) async fn stored_error(&self) -> Option<Error> {
        let lock = self.data.read().await;
        match &lock.metadata {
            Metadata::MetadataRecord(record) => record.error_data.clone(),
            Metadata::LegacyMetadata(_) => None,
        }
    }

    /// Returns the latest value-persistence outcome.
    pub async fn persistence_status(&self) -> PersistenceStatus {
        let lock = self.data.read().await;
        lock.persistence_status
    }

    /// Set the persistance status of the asset.
    /// Used by: `persist_with_status_tracking`, `record_persistence_result` in this module.
    ///
    /// Arguments:
    /// - `status`: Target status to store on the asset/metadata.
    /// - `error`: Error value to classify, record, or propagate.
    async fn set_persistence_status(&self, status: PersistenceStatus, error: Option<Error>) {
        let mut lock = self.data.write().await;
        lock.set_persistence_status(status, error);
    }

    /// Based on the error type assess if the persistence failure is due to non-serializability or some other issue.
    /// [ErrorType::SerializationError] is considered as non-serializable, any other error is considered as not persisted.
    /// Non-serializable status indicates that the asset value cannot be persisted in the current store due to its nature or representation,
    /// and thus lack of persistence is not an error.
    fn classify_persistence_error(error: &Error) -> PersistenceStatus {
        match error.error_type {
            ErrorType::SerializationError => PersistenceStatus::NonSerializable,
            ErrorType::ArgumentMissing
            | ErrorType::ActionNotRegistered
            | ErrorType::CommandAlreadyRegistered
            | ErrorType::ParseError
            | ErrorType::ParameterError
            | ErrorType::TooManyParameters
            | ErrorType::ConversionError
            | ErrorType::General
            | ErrorType::CacheNotSupported
            | ErrorType::UnknownCommand
            | ErrorType::NotSupported
            | ErrorType::NotAvailable
            | ErrorType::KeyNotFound
            | ErrorType::AssetNotFound
            | ErrorType::AssetNotSupported
            | ErrorType::KeyNotSupported
            | ErrorType::KeyNotAbsolute
            | ErrorType::KeyReadError
            | ErrorType::KeyWriteError
            | ErrorType::UnexpectedError
            | ErrorType::ExecutionError
            | ErrorType::DependencyVersionMismatch
            | ErrorType::DependencyCycle
            | ErrorType::StatusConflict
            | ErrorType::Cancelled
            | ErrorType::ConfigurationError => PersistenceStatus::NotPersisted,
        }
    }

    async fn record_persistence_result(&self, result: Result<SaveOutcome, Error>) {
        match result {
            Ok(SaveOutcome::Written) => {
                self.set_persistence_status(PersistenceStatus::Persisted, None)
                    .await;
            }
            // A skip is not a failure (no error is recorded) and not a write either.
            Ok(SaveOutcome::Skipped) => {
                self.set_persistence_status(PersistenceStatus::None, None)
                    .await;
            }
            Err(error) => {
                let status = Self::classify_persistence_error(&error);
                self.set_persistence_status(status, Some(error)).await;
            }
        }
    }

    /// Save to store and track persistence outcomes.
    /// Short-circuits for `stored: false`, then persists either in a background task or synchronously and records the resulting persistence status.
    /// Used by: `complete_evaluation`, `set_state`, `set_value` in this module.
    ///
    /// Arguments:
    /// - `save_in_background`: When true, performs persistence asynchronously in a spawned task.
    async fn persist_with_status_tracking(&self, save_in_background: bool) {
        // `stored: false` skips the write, so it is recorded as no attempt — `None`, as for a
        // cancelled save — never `Persisted`. A skipped write reported as `Persisted` sent
        // `AssetManager::to_override` down the branch that writes the metadata straight to the
        // store, leaving the metadata-only entry the flag exists to prevent.
        let not_stored = !self.data.read().await.metadata.stored();
        if not_stored {
            self.set_persistence_status(PersistenceStatus::None, None)
                .await;
            return;
        }

        // [opus B2] On wasm the inline path cannot spawn (no tokio runtime / `rt`), so persist
        // synchronously. Also on native: when the owning manager is in `Inline` mode, persist
        // synchronously so immediate evaluation stays fully spawn-free (runnable with no runtime).
        #[cfg(not(target_arch = "wasm32"))]
        {
            let envref = match self.try_get_envref().await {
                Ok(envref) => envref,
                Err(error) => {
                    self.record_persistence_result(Err(error)).await;
                    return;
                }
            };
            let inline = envref.get_asset_manager().eval_mode() == EvalMode::Inline;
            let assetref = self.clone();
            if save_in_background && !inline {
                tokio::spawn(async move {
                    // The asset holds its environment weakly; the save is bounded, so it pins it.
                    let _envref = envref;
                    assetref.save_and_recheck_inputs().await;
                });
            } else {
                self.save_and_recheck_inputs().await;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = save_in_background;
            self.save_and_recheck_inputs().await;
        }
    }

    /// Writes the asset to the store and records the outcome; after a write, re-checks its
    /// inputs (see [`Self::expire_written_copy_if_inputs_superseded`]).
    async fn save_and_recheck_inputs(&self) {
        let result = self.save_to_store().await;
        let written = matches!(result, Ok(SaveOutcome::Written));
        self.record_persistence_result(result).await;
        if written {
            self.expire_written_copy_if_inputs_superseded().await;
        }
    }

    /// After an uncached keyed asset was written: when one of its recorded inputs no longer holds
    /// the version it recorded, rewrite the stored copy as `Expired` with
    /// `Direct { StaleDependency }`.
    ///
    /// An uncached key has no registered asset, so a cascade that reached it during the run found
    /// at most an older stored copy, and the write then put a `Ready` copy back that a fresh
    /// process would serve. Checking after the write closes that window: a change landing later
    /// finds the stored copy and expires it. Registered (cached) and volatile assets are left to
    /// the cascade. Failures are only logged, as in [`expire_stored_copy`].
    ///
    /// Only the revision this asset wrote is expired: under `key_mutation_lock`, the stored copy
    /// must still carry this asset's version and dependency records, so a value installed by a
    /// concurrent `set_state` (or a newer run's write) after this one is left alone. Only a
    /// `Ready` asset is checked — `to_override` persists an `Override` while holding that lock,
    /// and the lock is not reentrant.
    async fn expire_written_copy_if_inputs_superseded(&self) {
        // One read, released before the dependency manager is asked (lock order as in
        // `record_dependency_on_asset`).
        let (key, records, version) = {
            let lock = self.data.read().await;
            if lock.status != Status::Ready {
                return;
            }
            let (records, version) = match &lock.metadata {
                Metadata::MetadataRecord(mr) if !mr.cached() => {
                    (mr.dependencies.clone(), lock.metadata.version())
                }
                Metadata::MetadataRecord(_) | Metadata::LegacyMetadata(_) => return,
            };
            match (&lock.key, lock.is_volatile) {
                (Some(key), false) => (key.clone(), records, version),
                (Some(_), true) | (None, _) => return,
            }
        };
        let Ok(envref) = self.try_get_envref().await else {
            return;
        };
        let manager = envref.get_asset_manager();
        let Some(dependency) = manager
            .dependency_manager()
            .superseded_record(&records)
            .await
        else {
            return;
        };
        let reason = ExpiryReason::Direct {
            cause: ExpiryCause::StaleDependency { dependency },
        };
        let store = envref.get_async_store();
        let _mutation = manager.key_mutation_lock().lock().await;
        let written_revision = match store.get_metadata(&key).await {
            Ok(stored) => {
                stored.version() == version && stored.get_dependencies() == records.as_slice()
            }
            Err(_) => false,
        };
        if written_revision {
            expire_stored_copy(&*manager, store, &key, &reason).await;
        }
    }

    /// Inform the asset that it has been submitted (sets status `Submitted`).
    ///
    /// Contract for an [`AssetManager`] implementation: call it once when the asset is accepted
    /// for evaluation but not yet running, before handing it to [`Self::run`]. A manager that
    /// runs the asset immediately and never queues it may skip it.
    ///
    /// A finished asset is left as it is, so re-parking a run that a cancel already finished
    /// cannot revive it.
    pub async fn submitted(&self) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        if lock.status.is_finished() {
            return Ok(());
        }
        lock.set_status(Status::Submitted)?;

        lock.service_tx
            .send(AssetServiceMessage::JobSubmitted)
            .map_err(|e| {
                Error::general_error(format!("Failed to send JobSubmitted message: {}", e))
            })
    }

    /// Process messages from the service channel
    pub(crate) async fn process_service_messages(&self) -> Result<(), Error> {
        eprintln!(
            "Starting to process service messages for asset {}",
            self.id()
        );
        let (service_rx_ref, notification_tx) = {
            let lock = self.data.read().await;
            (lock.service_rx.clone(), lock.notification_tx.clone())
        };

        let mut rx = service_rx_ref.lock().await;

        while let Some(msg) = rx.recv().await {
            if self.handle_service_message(msg, &notification_tx).await? {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Applies one service message; `true` when the loop should end (the job finished or
    /// failed). The body of [`Self::process_service_messages`], shared with the weak loop of a
    /// temporary asset ([`Self::new_temporary`]).
    async fn handle_service_message(
        &self,
        msg: AssetServiceMessage,
        notification_tx: &watch::Sender<AssetNotificationMessage>,
    ) -> Result<bool, Error> {
        eprintln!("Received message: {:?} by asset {}", msg, self.id());
        if self.is_finished().await {
            // Progress the command sent during its own run is applied even when the status
            // flipped to finished first. A run settles only after this loop has drained, so
            // that happens only when something else finished the asset meanwhile;
            // `finalize_primary_progress` then normalizes it. Once finalized, late progress
            // is dropped below.
            let in_run_progress = matches!(
                msg,
                AssetServiceMessage::UpdatePrimaryProgress(_)
                    | AssetServiceMessage::UpdateSecondaryProgress(_)
            ) && !self.data.read().await.progress_finalized;
            // Post-finish message policy: once the asset is finalized, DISPLAY-mutating and
            // control messages are dropped so a late producer cannot corrupt the terminal
            // state (status, progress) or resurrect processing. A late `LogMessage` is NOT
            // dropped here: it can at most append one log entry (harmless, and the contract
            // in specs tolerates it), and dropping it would race with legitimate in-run logs
            // that are dequeued just after the status flips to Ready on the fast path.
            let should_ignore = matches!(
                msg,
                AssetServiceMessage::UpdatePrimaryProgress(_)
                    | AssetServiceMessage::UpdateSecondaryProgress(_)
                    | AssetServiceMessage::JobSubmitted
                    | AssetServiceMessage::JobStarted
                    | AssetServiceMessage::Cancel
                    | AssetServiceMessage::ErrorOccurred(_)
            ) && !in_run_progress;
            if should_ignore {
                // Interim debug logging (WP-6 will migrate to `tracing::debug!`).
                if cfg!(debug_assertions) {
                    eprintln!(
                        "Dropping late service message {:?} for finished asset {}",
                        msg,
                        self.id()
                    );
                }
                return Ok(false);
            }
        }
        match msg {
            AssetServiceMessage::LogMessage(entry) => {
                // Forward log message to notification channel
                // Update metadata with log message
                let mut lock = self.data.write().await;
                lock.metadata.add_log_entry(entry)?;
                lock.save_metadata_to_store().await?;
                let _ = notification_tx.send(AssetNotificationMessage::LogMessage);
            }
            AssetServiceMessage::Cancel => {
                // A request only: the run decides the terminal status (single writer).
                let cause = self.own_cancellation_cause("cancelled").await;
                self.cancellation().await.request(cause);
            }
            AssetServiceMessage::UpdatePrimaryProgress(progress) => {
                eprintln!(
                    "Asset {} updating primary progress: {:?}",
                    self.id(),
                    progress
                );

                let mut lock = self.data.write().await;
                lock.metadata.set_primary_progress(&progress);
                lock.save_metadata_to_store().await?;
                let _ = notification_tx
                    .send(AssetNotificationMessage::PrimaryProgressUpdated(progress));
            }
            AssetServiceMessage::UpdateSecondaryProgress(progress_entry) => {
                let mut lock = self.data.write().await;
                lock.metadata.set_secondary_progress(&progress_entry);
                lock.save_metadata_to_store().await?;
                let _ = notification_tx.send(
                    AssetNotificationMessage::SecondaryProgressUpdated(progress_entry),
                );
            }
            AssetServiceMessage::JobSubmitted => {
                // `submitted()` set the status already. This loop runs only once the job has
                // been claimed, so a job that waited in the queue reads the message late and
                // must not rewind its `Processing` to `Submitted` — `cancel` would then take
                // a running job for an unstarted one and discard its result.
                let rewinds = {
                    let mut lock = self.data.write().await;
                    match lock.status {
                        Status::None | Status::Recipe => {
                            lock.set_status(Status::Submitted)?;
                            false
                        }
                        Status::Submitted => false,
                        Status::Dependencies
                        | Status::Processing
                        | Status::Partial
                        | Status::Directory
                        | Status::Error
                        | Status::Storing
                        | Status::Ready
                        | Status::Expired
                        | Status::Cancelled
                        | Status::Source
                        | Status::Override
                        | Status::Volatile => true,
                    }
                };
                if !rewinds {
                    self.save_metadata_to_store().await?;
                    let _ = notification_tx
                        .send(AssetNotificationMessage::StatusChanged(Status::Submitted));
                    let _ = notification_tx.send(AssetNotificationMessage::JobSubmitted);
                }
            }
            AssetServiceMessage::JobStarted => {
                self.set_status(Status::Processing).await?;
                self.save_metadata_to_store().await?;
                let _ = notification_tx
                    .send(AssetNotificationMessage::StatusChanged(Status::Processing));
                let _ = notification_tx.send(AssetNotificationMessage::JobStarted);
            }
            AssetServiceMessage::JobFinished => {
                return Ok(true);
            }
            AssetServiceMessage::JobFinishing => {
                // The message should not be sent, otherwise finishing is before results are recorder in the asset
                // let _ = notification_tx.send(AssetNotificationMessage::JobFinished);
                return Ok(true);
            }
            AssetServiceMessage::ErrorOccurred(error) => {
                // Unified failure routine (metadata-preserving, single notify).
                let _ = self.fail_asset(error).await;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Wait for the job finished notification.
    pub(crate) async fn wait_to_finish(&self) -> Result<(), Error> {
        let mut rx = self.subscribe_to_notifications().await;
        loop {
            let notification = rx.borrow().clone();
            eprintln!(
                "Waiting for asset {} to finish, current notification: {:?}",
                self.id(),
                notification
            );
            match notification {
                // `Removed` is terminal too: the asset has been unmapped (after being cancelled)
                // and will not finish, so a waiter must not hang on it.
                AssetNotificationMessage::JobFinished | AssetNotificationMessage::Removed => {
                    return Ok(());
                }
                _ => {}
            }
            rx.changed().await.map_err(|e| {
                Error::general_error(format!("Failed to receive notification: {}", e))
            })?;
        }
    }

    /// The number of entries in this asset's log, taken when a run starts so the run can tell
    /// its own entries from earlier ones.
    async fn log_len(&self) -> usize {
        match &self.data.read().await.metadata {
            Metadata::MetadataRecord(record) => record.log.len(),
            Metadata::LegacyMetadata(_) => 0,
        }
    }

    /// Turns a computed value into a failure when the run logged an error
    /// (`Context::error`), once the service loop has applied every message the run sent.
    ///
    /// `log_start` is [`Self::log_len`] at the start of the run; the failure carries the first
    /// error-level entry logged after it. Any other outcome is returned unchanged.
    async fn fail_on_drained_error(
        &self,
        outcome: RunOutcome<E::Value>,
        log_start: usize,
    ) -> RunOutcome<E::Value> {
        match outcome {
            RunOutcome::Computed(Ok(evaluation)) => {
                let logged = match &self.data.read().await.metadata {
                    Metadata::MetadataRecord(record) => record
                        .log
                        .iter()
                        .skip(log_start)
                        .find(|entry| entry.kind == LogEntryKind::Error)
                        .map(|entry| entry.message.clone()),
                    Metadata::LegacyMetadata(_) => None,
                };
                match logged {
                    Some(message) => {
                        // A failed evaluation keeps what it read, as when the evaluation itself
                        // fails (`evaluate_recipe_outcome`).
                        let mut lock = self.data.write().await;
                        for dep in evaluation.dependencies {
                            let _ = lock.metadata.add_dependency(dep);
                        }
                        RunOutcome::Computed(Err(Error::execution_error(message)))
                    }
                    None => RunOutcome::Computed(Ok(evaluation)),
                }
            }
            RunOutcome::Computed(Err(e)) => RunOutcome::Computed(Err(e)),
            RunOutcome::FinishedElsewhere(res) => RunOutcome::FinishedElsewhere(res),
            RunOutcome::CancelRequested => RunOutcome::CancelRequested,
        }
    }

    /// Turns how the race between computing and cancelling ended into this run's result:
    /// `Ok(true)` when this run finalized the asset, `Ok(false)` when someone else finished it
    /// first, `Err` when the run failed or was cancelled.
    async fn settle_run(&self, outcome: RunOutcome<E::Value>) -> Result<bool, Error> {
        match outcome {
            // Past the point of no return: finalizing and storing are not cancellable (D2).
            RunOutcome::Computed(Ok(evaluation)) => self.complete_evaluation(evaluation).await,
            RunOutcome::Computed(Err(e)) => Err(e),
            RunOutcome::FinishedElsewhere(res) => res.map(|()| false),
            RunOutcome::CancelRequested => {
                let cause = match self.cancellation().await.cause() {
                    Some(cause) => cause,
                    None => self.own_cancellation_cause("cancelled").await,
                };
                Err(cause)
            }
        }
    }

    /// The error a failed or cancelled run records. A cancellation is attributed to this asset's
    /// own cancel when one was requested (D12), and otherwise to the asset it names; one that
    /// names none gets this asset's identity.
    async fn attribute_run_error(&self, error: Error) -> Error {
        if !error.is_cancelled() {
            return error;
        }
        if let Some(own) = self.cancellation().await.cause() {
            return own;
        }
        if error.query.is_none() {
            return self.data.read().await.identify_in_error(error);
        }
        error
    }

    /// Records the outcome of a run once the service-message loop has drained, and releases its
    /// waiters. Exactly one terminal transition happens per run, and whoever makes it sends the
    /// single `JobFinished`.
    /// Used by: `run_with_future`, `run_with_future_inline` in this module.
    ///
    /// Arguments:
    /// - `result`: the run's result, from [`Self::settle_run`].
    /// - `psm_result`: output of process_service_messages task to check if the service loop finished without errors.
    async fn finish_run_with_result(
        &self,
        mut result: Result<bool, Error>,
        psm_result: Result<Result<(), Error>, PsmJoinError>,
    ) -> Result<(), Error> {
        match psm_result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                result = Err(e);
            }
            Err(e) => {
                if result.is_ok() {
                    result = Err(Error::general_error(format!(
                        "Failed to join process_service_messages task: {}",
                        e
                    )));
                } else {
                    let mut lock = self.data.write().await;
                    lock.metadata
                        .add_log_entry(LogEntry::error(format!(
                            "Failed to join process_service_messages task: {}",
                            e
                        )))
                        .ok();
                }
            }
        }

        match result {
            Err(e) => {
                let e = self.attribute_run_error(e).await;
                // Unified failure routine: preserves the metadata audit trail (with_error) instead
                // of replacing it (Metadata::from_error). It notifies when it finalizes; an asset
                // finished by someone else (a replacement) keeps its status. In memory only, as the
                // evaluation error path always has been.
                let _ = self.fail_asset_with(e.clone(), false).await;
                Err(e)
            }
            Ok(finalized_by_run) => {
                // Nothing finalized the asset — no evaluation result reached it — so finalize
                // now; with no data this records an error. Non-recursive: try_to_set_ready()
                // mutates local state only and never calls run().
                let finalized = finalized_by_run
                    || (is_in_flight(self.status().await) && self.try_to_set_ready().await);
                // Schedule expiration if asset has a finite expiration time
                let exp_time = self.expiration_time().await;
                if !exp_time.is_never() && !exp_time.is_expired() {
                    self.schedule_expiration(&exp_time).await;
                }
                if finalized {
                    let lock = self.data.read().await;
                    lock.notification_tx
                        .send(AssetNotificationMessage::JobFinished)
                        .ok();
                }
                Ok(())
            }
        }
    }

    /// Coordinates asset evaluation with the service-message loop.
    /// Spawns background asynchronous work with `tokio::spawn`.
    /// Used by: `run` in this module.
    ///
    /// `compute` is raced against this asset's cancellation request (polled first, so a result
    /// that is ready wins); its result is then completed outside the race.
    #[cfg(not(target_arch = "wasm32"))]
    async fn run_with_future<Fut>(&self, compute: Fut) -> Result<(), Error>
    where
        Fut: std::future::Future<Output = Result<RecipeEvaluation<E::Value>, Error>>,
    {
        self.resolve_volatility_before_evaluation().await;
        if self.status().await.is_finished() {
            return Ok(()); // Already finished
        }
        let cancellation = self.cancellation().await;
        // Every run starts uncommitted: a commit left by an earlier run must not shield this one.
        cancellation.reopen();
        let log_start = self.log_len().await;
        let assetref = self.clone();
        // all service messages should be processed, therefore they run in a separate task
        let psm = tokio::spawn(async move { assetref.process_service_messages().await });
        let outcome = if cancellation.is_requested() {
            // Requested before the job started: the command is never invoked.
            RunOutcome::CancelRequested
        } else {
            tokio::select! {
                biased;
                res = compute => RunOutcome::Computed(res),
                res = self.wait_to_finish() => RunOutcome::FinishedElsewhere(res),
                _ = cancellation.requested() => RunOutcome::CancelRequested,
            }
        };
        self.service_sender()
            .await
            .send(AssetServiceMessage::JobFinishing)
            .ok(); // Notify the service loop that the job is finishing, so it should smoothly end.
        let psm_result = psm.await;
        // The outcome is settled only once the loop has drained, so every message the run sent
        // (an error-level log entry included) has been applied first and can decide it.
        let outcome = self.fail_on_drained_error(outcome, log_start).await;
        let result = self.settle_run(outcome).await;
        self.finalize_primary_progress().await;
        self.finish_run_with_result(result, psm_result).await
    }

    /// Runs this asset's evaluation under the spawning harness.
    ///
    /// `payload` is the optional execution payload; `None` is ordinary evaluation. There is one
    /// evaluation body behind both, so what differs between entry points is the asset they were
    /// given, never how it is evaluated.
    ///
    /// This is the native / queued primitive (see `CORE-TOKIO-REMOVAL`): it spawns the service
    /// message loop on the tokio runtime, so it is not available on wasm32. Call it at most once
    /// per asset, from the single party that owns the run; the asset's waiters are released when
    /// it returns. Managers that must not spawn use [`Self::run_inline`].
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn run(&self, payload: Option<E::Payload>) -> Result<(), Error> {
        self.run_with_future(self.compute(payload)).await
    }

    /// Single-task (spawn-free) variant of [`run_with_future`] used by immediate-mode managers.
    /// The service-message loop runs concurrently via `futures::join!` (not `tokio::spawn`), and
    /// the evaluate/wait race uses `futures::select!` — both executor-agnostic, so this compiles
    /// and runs on `wasm32` with no tokio runtime. Sound because the psm loop terminates on the
    /// `JobFinishing` message sent below (see `finish_run_with_result` note).
    pub(crate) async fn run_with_future_inline<Fut>(&self, compute: Fut) -> Result<(), Error>
    where
        Fut: core::future::Future<Output = Result<RecipeEvaluation<E::Value>, Error>>,
    {
        use futures::FutureExt;
        self.resolve_volatility_before_evaluation().await;
        if self.status().await.is_finished() {
            return Ok(());
        }
        // Execute-once. The `is_finished()` check above is not sufficient on its own: a command
        // that yields leaves a window in which two callers both observe "not finished" and both
        // run the body (`INLINE-PATH-LACKS-EXECUTE-ONCE`). The claim closes it atomically.
        //
        // A caller that does not get the claim **waits** for the running evaluation rather than
        // failing — refusing it breaks the legitimate case of two tasks awaiting the same asset,
        // which is what a genuinely async command produces. If that run is dropped, the waiter
        // takes the claim over and runs the asset itself.
        let claim = match self.claim_or_wait_inline().await? {
            Some(claim) => claim,
            None => return Ok(()),
        };
        let cancellation = self.cancellation().await;
        // Every run starts uncommitted: a commit left by an earlier run must not shield this one.
        cancellation.reopen();
        let log_start = self.log_len().await;
        let eval_side = async {
            let outcome = if cancellation.is_requested() {
                RunOutcome::CancelRequested
            } else {
                let wait = self.wait_to_finish().fuse();
                let ev = compute.fuse();
                let requested = cancellation.requested().fuse();
                futures::pin_mut!(wait, ev, requested);
                futures::select_biased! {
                    res = ev => RunOutcome::Computed(res),
                    res = wait => RunOutcome::FinishedElsewhere(res),
                    () = requested => RunOutcome::CancelRequested,
                }
            };
            self.service_sender()
                .await
                .send(AssetServiceMessage::JobFinishing)
                .ok();
            outcome
        };
        let psm_side = self.process_service_messages();
        let (outcome, psm_result) = futures::join!(eval_side, psm_side);
        // Settled after the loop has drained, so the outcome does not depend on scheduling.
        let outcome = self.fail_on_drained_error(outcome, log_start).await;
        let result = self.settle_run(outcome).await;
        self.finalize_primary_progress().await;
        // The run reached its end, so the status it leaves behind is the real one; the guard must
        // not rewind it. A panic or early return skips this and the `Drop` repair applies instead.
        claim.complete();
        // Wrap the inline psm outcome as the JoinError-free `Ok(..)` variant so the shared
        // `finish_run_with_result` is reused unchanged.
        self.finish_run_with_result(result, Ok(psm_result)).await
    }

    /// Claims the inline run, or waits until it is no longer needed.
    ///
    /// `Ok(Some(claim))`: this caller runs the asset, either at once or after the previous
    /// runner's future was dropped and `InlineRunClaim::drop` returned the asset to `Recipe`.
    /// `Ok(None)`: the asset finished or was removed while waiting, so there is nothing to run.
    ///
    /// The subscription is taken **before** the first claim attempt: a `watch` receiver marks the
    /// current value as seen, so a repair landing between a failed claim and a later subscription
    /// would never wake the waiter.
    async fn claim_or_wait_inline(&self) -> Result<Option<InlineRunClaim<E>>, Error> {
        let mut rx = self.subscribe_to_notifications().await;
        loop {
            // Removal is terminal and is the last message an asset sends, so it is checked before
            // the claim: an asset repaired to `Recipe` and then removed must not be run again.
            if matches!(*rx.borrow(), AssetNotificationMessage::Removed) {
                return Ok(None);
            }
            if let Some(claim) = self.try_claim_for_run_inline().await? {
                return Ok(Some(claim));
            }
            if self.status().await.is_finished() {
                return Ok(None);
            }
            let notification = rx.borrow().clone();
            match notification {
                AssetNotificationMessage::JobFinished => return Ok(None),
                AssetNotificationMessage::Removed
                | AssetNotificationMessage::Initial
                | AssetNotificationMessage::JobSubmitted
                | AssetNotificationMessage::JobStarted
                | AssetNotificationMessage::StatusChanged(_)
                | AssetNotificationMessage::ValueProduced
                | AssetNotificationMessage::ErrorOccurred(_)
                | AssetNotificationMessage::LogMessage
                | AssetNotificationMessage::PrimaryProgressUpdated(_)
                | AssetNotificationMessage::SecondaryProgressUpdated(_)
                | AssetNotificationMessage::Expired => {}
            }
            rx.changed().await.map_err(|e| {
                Error::general_error(format!("Failed to receive notification: {}", e))
            })?;
        }
    }

    /// Inline (spawn-free) counterpart of [`Self::run`]: evaluation and the service-message loop
    /// are polled together in the caller's task. Use this one on wasm32, and in any manager that
    /// must not spawn.
    ///
    /// Safe to call from several tasks: one claims the run, and the others wait for it to finish.
    /// On an asset that has already finished it returns at once. If the returned future of the
    /// running caller is dropped before completion, the asset's status is repaired to `Recipe`
    /// and one of the waiting callers takes the run over. When the repair cannot take the lock,
    /// the asset is marked abandoned instead, and the next inline claim takes the run over.
    pub async fn run_inline(&self, payload: Option<E::Payload>) -> Result<(), Error> {
        self.run_with_future_inline(self.compute(payload)).await
    }

    /// Claims a closure asset's native run: `Submitted` becomes `Processing` under the write lock,
    /// so a cancel from now on is a request the run answers. `Ok(false)`: it was cancelled before
    /// the claim, and the closure must not run. The inline harness claims through
    /// [`Self::try_claim_for_run_inline`] instead.
    #[cfg(not(target_arch = "wasm32"))]
    async fn claim_closure_run(&self) -> Result<bool, Error> {
        let mut lock = self.data.write().await;
        match lock.status {
            Status::Submitted => {
                lock.set_status(Status::Processing)?;
                let _ = lock
                    .notification_tx
                    .send(AssetNotificationMessage::StatusChanged(Status::Processing));
                Ok(true)
            }
            Status::Cancelled => Ok(false),
            Status::None
            | Status::Directory
            | Status::Recipe
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Source
            | Status::Override
            | Status::Volatile => Err(lock.identify_in_error(Error::general_error(format!(
                "closure asset cannot run from status {:?}",
                lock.status
            )))),
        }
    }

    /// The evaluation body of a closure asset ([`ClosureAsset`]): [`Self::compute`] with the
    /// closure in place of the recipe. The closure gets this asset's context, with `payload`
    /// installed; what it read is recorded as the asset's dependencies, and its result `T` is
    /// written to `out`. A panic is an error, as in `compute`.
    async fn compute_closure<T, F, Fut>(
        &self,
        body: F,
        payload: Option<E::Payload>,
        out: &mut Option<T>,
    ) -> Result<RecipeEvaluation<E::Value>, Error>
    where
        F: FnOnce(Context<E>) -> Fut,
        Fut: std::future::Future<Output = Result<(E::Value, T), Error>>,
    {
        use futures::FutureExt;
        let evaluation = async {
            self.resolve_volatility_before_evaluation().await;
            let mut context = self.create_context().await;
            if let Some(payload) = payload {
                context.set_payload(payload);
            }
            let context_for_deps = context.clone(); // shares pending_dependencies
            let (value, result) = match body(context).await {
                Ok(produced) => produced,
                Err(error) => {
                    // As `evaluate_recipe_outcome`: a failed run keeps what it read.
                    let observed_deps = context_for_deps.take_pending_dependencies().await;
                    let mut lock = self.data.write().await;
                    for dep in observed_deps {
                        let _ = lock.metadata.add_dependency(dep);
                    }
                    return Err(error);
                }
            };
            context_for_deps.check_resolved_volatility().await?;
            let dependencies = context_for_deps.take_pending_dependencies().await;
            *out = Some(result);
            Ok(RecipeEvaluation {
                value: Arc::new(value),
                dependencies,
                origin: ValueOrigin::Computed,
            })
        };
        // AssertUnwindSafe: see `compute`; the partial state is discarded with the error.
        match std::panic::AssertUnwindSafe(evaluation).catch_unwind().await {
            Ok(result) => result,
            Err(panic) => Err(Error::general_error(format!(
                "evaluation panicked: {}",
                panic_message(panic.as_ref())
            ))),
        }
    }

    /// Fetch initial state and recipe of the asset
    /// Used by: `evaluate_recipe_outcome` in this module.
    async fn initial_state_and_recipe(&self) -> (State<E::Value>, Recipe) {
        let lock = self.data.read().await;
        (lock.initial_state.clone(), lock.recipe.clone())
    }

    /// Resolves the recipe and applies it, returning the produced state.
    ///
    /// Resolves a key recipe through the recipe provider when necessary, hands off to the key's
    /// registered owner when there is one, and records observed dependencies. It does not install
    /// the value or persist it; [`Self::evaluate`] does that.
    async fn evaluate_recipe_outcome(
        &self,
        payload: Option<E::Payload>,
    ) -> Result<RecipeEvaluation<E::Value>, Error> {
        self.resolve_volatility_before_evaluation().await;
        // The record of this key's dependency on its own recipe, at the version just resolved
        // (`specs/design/recipe-dependency-versions/`): an edit of the recipe expires the key.
        let mut own_recipe_record: Option<DependencyRecord> = None;
        let (input_state, recipe) = {
            let (input_state, recipe) = self.initial_state_and_recipe().await;
            if let Ok(Some(key)) = recipe.key() {
                let envref = self.try_get_envref().await?;
                let manager = envref.get_asset_manager();
                // Who owns this key? Asked with a map read, never with an evaluation:
                // `AssetManager::get` would run the asset inline under an inline manager, and
                // this asset *is* that asset, so it recursed until the wasm stack was gone.
                // See `specs/design/keyed-recipe-ownership/`.
                match manager.owned_key_asset(&key).await {
                    // Another asset is the registered owner: delegate to it.
                    Some(asset) if asset.id() != self.id() => {
                        eprintln!(
                            "Delegating evaluation of asset {} to asset {}",
                            self.id(),
                            asset.id()
                        );
                        // Delegation is a *hand-off*, not a dependency: the owner was looked up
                        // with this asset's own recipe key, so both assets are the same node of
                        // the dependency graph and there is no edge to record. The call is kept
                        // because it stays correct if a delegate is ever registered under a key
                        // other than its own recipe key; the same-node case is exempted inside
                        // `record_dependency_on_asset`, which is what used to fail the whole
                        // branch with a spurious cycle (ASSET-KEYED-DELEGATION-ALWAYS-CYCLES).
                        //
                        // The wait itself still goes through the shared, claim-based primitive
                        // rather than a bare `get()` — that is the F-1 inline guard: it drains
                        // this asset's own local queue, direct-claims the child if still runnable
                        // (no queue slot consumed), or subscribes — guaranteeing progress for
                        // pure-key delegation chains without the old ad-hoc inline run.
                        self.record_dependency_on_asset(&asset).await?;
                        let envref = self.try_get_envref().await?;
                        let manager = envref.get_asset_manager();
                        let state = manager.wait_for_dependency(self, &asset).await?;
                        if state.metadata.is_volatile() {
                            // The owner turned volatile during its run: so is its value, here too.
                            self.set_volatile_during_run(&format!(
                                "the owner of key {} is volatile",
                                key
                            ))
                            .await?;
                        }
                        return Ok(RecipeEvaluation {
                            value: state.data_unchecked().clone(),
                            // A hand-off transfers the value, not the owner's metadata record —
                            // except for the version, which is the one field that must cross.
                            // Both assets are the same graph node, and a parent reads the version
                            // from *this* asset while the manager holds the one registered by the
                            // owner, so any inequality makes a fresh parent look stale.
                            dependencies: Vec::new(),
                            origin: ValueOrigin::Delegated {
                                version: state.metadata.version(),
                            },
                        });
                    }
                    // This asset is the registered owner, or nothing is registered — a
                    // volatile key, which the manager deliberately never registers, or an
                    // untracked asset built from a key recipe. Either way the recipe is
                    // resolved and evaluated here.
                    Some(_) | None => {
                        let refusal = self.data.write().await.fast_track_refusal.take();
                        if let Some(FastTrackRefusal {
                            error,
                            overrides_recipe: true,
                        }) = refusal
                        {
                            return Err(error);
                        }
                        let recipe = match envref
                            .clone()
                            .get_recipe_provider()
                            .recipe_opt(&key, envref.clone())
                            .await?
                        {
                            Some(recipe) => recipe,
                            // Nothing can recompute the key: say why the stored value was not
                            // used, or that there is none.
                            None => {
                                return Err(refusal
                                    .map(|refusal| refusal.error)
                                    .unwrap_or_else(|| Error::asset_not_found(&key)))
                            }
                        };
                        // Keys are a payload boundary: reject a keyed recipe that requires an
                        // evaluation payload, since no payload can reach a keyed asset.
                        recipe.to_plan_for_key(envref.get_command_metadata_registry(), &key)?;
                        // Boxed: this frame is on the evaluation's deep path (wasm stack).
                        let recipe_version = {
                            use crate::maybe_send::MaybeBoxed;
                            let manager = manager.clone();
                            let key = key.clone();
                            let recipe = recipe.clone();
                            async move {
                                register_recipe_version(manager.as_ref(), &key, Some(&recipe))
                                    .await
                            }
                            .maybe_boxed()
                            .await
                        };
                        own_recipe_record = Some(DependencyRecord::new(
                            DependencyKey::from_recipe_key(&key),
                            recipe_version,
                        ));
                        // Consumed only now, after the registration above: a cascade that
                        // registration starts (an edge from an earlier run) must not supersede
                        // the run that is reading the current recipe.
                        {
                            let mut lock = self.data.write().await;
                            lock.note_consumed(DependencyRecord::new(
                                DependencyKey::from_recipe_key(&key),
                                recipe_version,
                            ));
                            lock.consumed_recipe_version = Some(recipe_version);
                        }
                        // The asset starts with an ad-hoc key recipe before provider lookup. Once
                        // the stored recipe is resolved, make its identity and human-facing
                        // metadata the asset's authoritative recipe metadata.
                        {
                            let mut lock = self.data.write().await;
                            lock.recipe = recipe.clone();
                            lock.recipe_sets_title = !recipe.title.is_empty();
                            lock.recipe_sets_description = !recipe.description.is_empty();
                            if let Metadata::MetadataRecord(metadata) = &mut lock.metadata {
                                metadata
                                    .with_title(recipe.title.clone())
                                    .with_description(recipe.description.clone());
                                // The provider's recipe is now authoritative; agree with it even
                                // if the flags read at construction (from a recipe resolved
                                // slightly earlier, in `get_resource_asset`) differed.
                                metadata.stored = recipe.stored;
                                // A recipe stating no strategy leaves the flag the manager
                                // recorded at construction (`Some(false)` when unregistered).
                                if let Some(cached) = recipe.explicit_cached_flag() {
                                    metadata.cached = Some(cached);
                                }
                            }
                        }
                        // A source recipe computes nothing: its value is the stored data, which
                        // the fast track would have loaded. Reaching here means there is none, or
                        // it could not be read — the evaluation fails and nothing is stored.
                        if recipe.is_source_declaration() {
                            return Err(refusal
                                .map(|refusal| refusal.error)
                                .unwrap_or_else(|| Error::key_not_found(&key)));
                        }
                        eprintln!(
                            "Evaluating asset {} using its own recipe for key {}:\n{}\n",
                            self.id(),
                            key,
                            recipe
                        );
                        (input_state, recipe)
                    }
                }
            } else {
                (input_state, recipe)
            }
        };

        eprintln!("Evaluating recipe {:?}", &recipe);
        let envref = self.try_get_envref().await?;
        /*
        let plan = {
            let cmr = envref.0.get_command_metadata_registry();
            recipe.to_plan(cmr)?
        };
        */
        let mut context = self.create_context().await;
        // The payload is *moved* into the context, never cloned: `PayloadType` is not required to
        // be `Clone`, and a payload is per-call state that must not be shared between assets.
        if let Some(payload) = payload {
            context.set_payload(payload);
        }
        let context_for_deps = context.clone(); // shares pending_dependencies Arc
        if let Some(record) = own_recipe_record {
            context.add_dependency(record).await;
        }
        eprintln!("Applying recipe");
        let res = match envref.apply_recipe(input_state, recipe, context).await {
            Ok(res) => res,
            Err(error) => {
                // A failed evaluation keeps what it read, so a caller that recovers the failure
                // (`Context::apply_ad_hoc` under a template's `expand` mode) can pass it on.
                let observed_deps = context_for_deps.take_pending_dependencies().await;
                let mut lock = self.data.write().await;
                for dep in observed_deps {
                    let _ = lock.metadata.add_dependency(dep);
                }
                return Err(error);
            }
        };
        //eprintln!("Recipe evaluated, result: {:?}", &res);

        // A volatile dependency makes this asset volatile, however the command waited for it
        // (`specs/design/runtime-volatility/`). Recorded on the asset before it is finalized.
        context_for_deps.check_resolved_volatility().await?;

        // Observed dependencies travel back as data, to be merged into the live metadata by
        // `evaluate`. Every entry point records them; this is the asymmetry the issue names.
        let observed_deps = context_for_deps.take_pending_dependencies().await;

        Ok(RecipeEvaluation {
            value: res,
            dependencies: observed_deps,
            origin: ValueOrigin::Computed,
        })
    }

    /// **The single evaluation body.** Every entry point reaches evaluation through this.
    ///
    /// Private on purpose: an `AssetRef` is constructed and managed by the asset manager, so
    /// evaluation is entered through the manager, never on a handle a caller happens to hold.
    ///
    /// The order is invariant and parts of it are load-bearing:
    ///
    /// 1. resolve volatility;
    /// 2. resolve the recipe — hand off to the key's registered owner, or resolve through the
    ///    recipe provider — and apply it, with `payload` installed on the context;
    /// 3. record observed dependencies in metadata, for **every** entry point;
    /// 4. install the value, its type identifier and type name;
    /// 5. [`Self::try_to_set_ready`] — the single status authority — **before** the notification
    ///    and **before** persistence, so nothing observes or stores a non-final status;
    /// 6. notify `ValueProduced`;
    /// 7. persist, if this is a keyed asset and this evaluation did not hand off;
    /// 8. register with the dependency manager, which is self-limiting on status and ownership.
    ///
    /// Steps 1-2 are [`Self::compute`], which the run races against cancellation; steps 3-8 are
    /// [`Self::complete_evaluation`], which is not cancellable once it starts.
    ///
    /// `payload` carries per-call caller context. It is deliberately not part of an asset's
    /// identity, so an asset evaluated with one is never shared, reused, or persisted as loadable.
    ///
    /// **A panic is an error.** A command that panics (a bug in it, an `unwrap` in a library it
    /// calls) yields `Err` here, naming the panic, so both run harnesses take their ordinary error
    /// path: the asset becomes `Error` and its waiters are released. Unwinding past the harness
    /// would instead leave the run claim armed, and its `Drop` repair would re-submit the asset to
    /// run — and panic — again, forever (`COMMAND-PANIC-HANGS-EVALUATION`). Where panics abort
    /// (wasm32 by default) there is nothing to catch, and this changes nothing.
    async fn compute(
        &self,
        payload: Option<E::Payload>,
    ) -> Result<RecipeEvaluation<E::Value>, Error> {
        use futures::FutureExt;
        let body = async {
            self.resolve_volatility_before_evaluation().await;
            self.evaluate_recipe_outcome(payload).await
        };
        // AssertUnwindSafe: after a panic the evaluation's partial state is discarded — the asset
        // is failed through the same path as any other error — so no broken invariant is observed.
        match std::panic::AssertUnwindSafe(body).catch_unwind().await {
            Ok(result) => result,
            Err(panic) => Err(Error::general_error(format!(
                "evaluation panicked: {}",
                panic_message(panic.as_ref())
            ))),
        }
    }

    /// The evaluation body without the run harness, for tests that evaluate an asset directly.
    #[cfg(test)]
    async fn evaluate(&self, payload: Option<E::Payload>) -> Result<(), Error> {
        let outcome = self.compute(payload).await?;
        self.complete_evaluation(outcome).await.map(|_| ())
    }

    /// Steps 3-8 of the evaluation body (see [`Self::compute`]): install the computed value,
    /// finalize, notify, persist and register. Returns whether it finalized; a result that
    /// arrives after the asset was finished elsewhere (replaced) is discarded.
    async fn complete_evaluation(
        &self,
        outcome: RecipeEvaluation<E::Value>,
    ) -> Result<bool, Error> {
        {
            {
                let RecipeEvaluation {
                    value,
                    dependencies,
                    origin,
                } = outcome;
                // A dependency the run recorded itself (`Context::add_dependency`) rather than
                // waited for may have been rewritten since: nothing compared its version, and the
                // edge that would have caught the write does not exist yet. Checked before the
                // lock, which the dependency manager's read must not be taken under.
                let superseded = match self.try_get_envref().await {
                    Ok(envref) => {
                        envref
                            .get_asset_manager()
                            .dependency_manager()
                            .superseded_record(&dependencies)
                            .await
                    }
                    Err(_) => None,
                };
                {
                    // Merge into the live metadata rather than installing a snapshot: the
                    // service-message loop is writing progress and log entries to this same
                    // record while evaluation runs, and a wholesale replacement drops them.
                    let mut lock = self.data.write().await;
                    if !is_in_flight(lock.status) {
                        // Replaced or otherwise finished while the command ran: the late result
                        // must change neither this asset nor the store (AC-8).
                        return Ok(false);
                    }
                    if let Some(dependency) = superseded {
                        lock.note_stale_dependency(dependency);
                    }
                    lock.metadata
                        .with_type_identifier(value.identifier().to_string())
                        .with_type_name(value.type_name().to_string());
                    merge_dependencies(&mut lock.metadata, dependencies);
                    lock.data = Some(value);
                    // Every other value-installing path clears this (`set_value`, `set_state`),
                    // and this one is about to write it. Leaving a stale binary here would let
                    // `save_to_store` persist the *old* bytes under the *new* metadata, silently
                    // (`EVALUATE-DOES-NOT-CLEAR-CACHED-BINARY`).
                    lock.binary = None;
                }

                // ORDERING IS LOAD-BEARING. The version is derived *before* the status changes and
                // installed *with* it, in one write transaction, so no observer can see this asset
                // readable without its version. Deriving it afterwards would leave a window — both
                // `AssetRef::get` and `wait_for_dependency` re-poll on any wake-up, not only on
                // `ValueProduced` — in which a delegate hands on `None`, and a parent records
                // `Version::unknown()` for a dependency that does have one.
                //
                // See `specs/design/keyed-expiry-cascade-fix/` Phase 2, Revision 2.5 (C5).
                let prepared = self.prepare_version(origin).await;
                // Finalize status and expiration in one place (replaces inline match block).
                // Must happen before persistence so poll_state() returns Some for serialization.
                if !self.finalize_status_with_version(prepared).await {
                    // Finished elsewhere between the check above and here.
                    return Ok(false);
                }
                let (save_in_background, lock_is_volatile, stale_dependency) = {
                    let lock = self.data.read().await;
                    let _ = lock
                        .notification_tx
                        .send(AssetNotificationMessage::ValueProduced);
                    (
                        lock.save_in_background,
                        lock.is_volatile,
                        lock.stale_dependency.clone(),
                    )
                };

                // Write iff this is a keyed asset and this evaluation did not hand off. A
                // non-keyed asset has no place in the store, so it must not even attempt a write:
                // attempting one and failing deep inside `save_to_store` would record a spurious
                // "cannot determine key" warning on every query and ad-hoc evaluation.
                // A delegated evaluation must not persist. The `is_keyed` half is the original
                // reason; the second is that the hand-off carries no dependency records, so a
                // stored delegating asset would hold a real version with an empty dependency list
                // — which `try_fast_track` later reads as "nothing to check".
                let (is_keyed, detached) = {
                    let lock = self.data.read().await;
                    (lock.key.is_some(), lock.detached)
                };
                if detached {
                    // Superseded and detached: it finished `Expired` (the stale route), and that
                    // is all. The key belongs to the current run, so nothing is stored,
                    // registered or cascaded (`cancel-superseded-evaluations` AC-7).
                    self.release_detached_slot().await;
                    return Ok(true);
                }
                if is_keyed && matches!(origin, ValueOrigin::Computed) {
                    self.persist_with_status_tracking(save_in_background).await;
                }
                if is_keyed && stale_dependency.is_none() && !lock_is_volatile {
                    // A valid result ends the key's detached run, if any (AC-6).
                    self.cancel_detached_run_of_key().await;
                }

                // Register in DM for non-volatile assets.
                if lock_is_volatile {
                    // A volatile asset is not a dependency-graph node.
                } else if let Some(dependency) = stale_dependency {
                    // `track_asset` refuses an `Expired` asset, and this one is `Expired` — but
                    // only in the "do not cache me" sense. It holds a freshly computed value with
                    // a NEW content version, so its dependents are built on the key's previous
                    // content and must be invalidated. Letting the gate refuse it would leave the
                    // graph asserting the key still holds what it held before.
                    //
                    // `bound_owner_key`, not `lock.key`: it returns `None` for a keyed
                    // non-owner, which is what makes a *delegating* asset — which can carry this
                    // same flag, since delegation waits through `wait_for_dependency` — register
                    // nothing under the real owner's key.
                    let owner_key = self.bound_owner_key().await.ok().flatten();
                    if let Some(key) = owner_key {
                        let records = {
                            let lock = self.data.read().await;
                            match &lock.metadata {
                                Metadata::MetadataRecord(mr) => mr.dependencies.clone(),
                                Metadata::LegacyMetadata(_) => Vec::new(),
                            }
                        };
                        let envref = self.try_get_envref().await?;
                        let manager = envref.get_asset_manager();
                        let dm = manager.dependency_manager();
                        // No `data` lock is held across this: the DM takes its own locks and,
                        // through `version_for_tracking`, this asset's write lock.
                        let expired = dm.track_keyed_asset(self, &key, &records).await;
                        // The dependents get `Cascaded { StaleDependency, root: this asset, via }`
                        // (Phase 2, Revision 2 clarification 1): `expired.root` is this key, and
                        // the cause still names the stale input.
                        manager
                            .expire_dependencies_result(
                                expired,
                                ExpiryCause::StaleDependency { dependency },
                            )
                            .await;
                    }
                } else {
                    let envref = self.try_get_envref().await?;
                    let manager = envref.get_asset_manager();
                    let dm = manager.dependency_manager();
                    let expired = dm.track_asset(self).await;
                    // Read after `track_asset`, which may have assigned a fallback version.
                    let version = self
                        .data
                        .read()
                        .await
                        .metadata
                        .version()
                        .unwrap_or(Version::unknown());
                    manager
                        .expire_dependencies_result(expired, ExpiryCause::Updated { version })
                        .await;
                    // A dependency written between the check above and `track_asset` found no
                    // edge to this asset; now that the edges exist, a later write finds them.
                    self.expire_if_superseded().await?;
                }

                Ok(true)
            }
        }
    }

    /// Expires this asset when one of its recorded dependencies no longer holds the version it
    /// recorded — `Direct { StaleDependency }`, and for a keyed owner its dependents cascade with
    /// the same cause. Called once its edges are registered, so a write after this finds them.
    ///
    /// A keyed asset is expired under `key_mutation_lock`, and only while no other asset is
    /// registered for its key: expiring persists the metadata under the key, and an asset a
    /// concurrent `set_state` replaced must not overwrite the replacement's stored metadata.
    async fn expire_if_superseded(&self) -> Result<(), Error> {
        let records = match &self.data.read().await.metadata {
            Metadata::MetadataRecord(mr) => mr.dependencies.clone(),
            Metadata::LegacyMetadata(_) => Vec::new(),
        };
        let envref = self.try_get_envref().await?;
        let manager = envref.get_asset_manager();
        let Some(dependency) = manager
            .dependency_manager()
            .superseded_record(&records)
            .await
        else {
            return Ok(());
        };
        let mutation = match self.key().await {
            Some(key) => {
                let guard = manager.key_mutation_lock().lock().await;
                match manager.lookup_key_asset(&key) {
                    Some(current) if current.id() != self.id() => return Ok(()),
                    Some(_) | None => Some(guard),
                }
            }
            None => None,
        };
        self.expire_without_cascade(ExpiryReason::Direct {
            cause: ExpiryCause::StaleDependency {
                dependency: dependency.clone(),
            },
        })
        .await?;
        // The cascade takes no `key_mutation_lock`; released first all the same.
        drop(mutation);
        if let Some(key) = self.bound_owner_key().await.ok().flatten() {
            manager
                .cascade_expire_dependents(
                    &DependencyKey::from(&key),
                    ExpiryCause::StaleDependency { dependency },
                )
                .await;
        }
        Ok(())
    }

    /// Persists metadata updates to the configured async store.
    /// Used by: `persist_with_status_tracking`
    async fn save_to_store(&self) -> Result<SaveOutcome, Error> {
        // A cancelled asset holds no value to write. The run never persists one (it persists only
        // what it finalized), so this is a defensive check against a caller persisting it anyway.
        if self.status().await == Status::Cancelled {
            eprintln!(
                "Asset {} cancelled, skipping store write in save_to_store",
                self.id()
            );
            return Ok(SaveOutcome::Skipped);
        }

        // `binary_unchecked`, not `poll_binary`: persisting is not a read of the asset's exposed
        // value, and this path runs at statuses the read gate hides. `AssetRef::set_state`
        // persists with whatever status the caller supplied — reachable from `Context::set_state`
        // — so consulting the gate here would turn a successful persist into an error.
        let mut x = {
            let lock = self.data.read().await;
            lock.binary_unchecked()
        };
        if x.is_none() {
            x = self.serialize_to_binary().await?;
        }

        if let Some((data, metadata)) = x {
            let lock = self.data.read().await;

            // Double-check after potentially long serialization
            if lock.status == Status::Cancelled {
                eprintln!(
                    "Asset {} cancelled after serialization, skipping store write",
                    self.id()
                );
                return Ok(SaveOutcome::Skipped);
            }

            let envref = lock.try_get_envref()?;
            let store = envref.get_async_store();
            // Only a keyed asset may be written, and the key is the one recorded at construction
            // — the same one `mark_expired_status` invalidates under, which was a *different*
            // derivation before this change (with opposite precedence, so the two could disagree
            // and an asset could be written under a key it could never invalidate).
            let key = lock.key.clone();
            let is_volatile = lock.is_volatile;
            drop(lock);
            if let Some(key) = key.as_ref() {
                // `stored: false` — the produced value is not written, and no metadata-only
                // entry is left either. An existing stored copy is unaffected: this only guards
                // the write.
                if !metadata.stored() {
                    eprintln!(
                        "Asset {} has stored()==false for key {}, skipping store write",
                        self.id(),
                        key
                    );
                    return Ok(SaveOutcome::Skipped);
                }
                // Ownership is approximated by keyedness. Registration is the manager's own
                // caching decision, and a volatile keyed asset is deliberately never registered,
                // so only a *non-volatile* keyed asset that is not the registered owner is
                // suspicious — record it rather than failing, since it is legal today.
                // See `ASSET-REGISTRATION-OWNERSHIP-CONTRACT`.
                // An uncached (`cached: false`) asset is never registered either, by design, so
                // the warning is skipped for it too, exactly as for a volatile asset.
                if !is_volatile && metadata.cached() {
                    let manager = envref.get_asset_manager();
                    let registered_is_self = manager
                        .owned_key_asset(key)
                        .await
                        .map(|owner| owner.id() == self.id())
                        .unwrap_or(false);
                    if !registered_is_self {
                        let mut lock = self.data.write().await;
                        let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                            "Keyed asset {} wrote to '{}' while not the registered owner of that \
                             key; ownership is approximated by keyedness \
                             (ASSET-REGISTRATION-OWNERSHIP-CONTRACT)",
                            self.id(),
                            key
                        )));
                    }
                }
                // A metadata snapshot the service loop queued during the run is older than this
                // one; dropped first, so it cannot overwrite the value's metadata afterwards.
                // The metadata written is then read again, so a snapshot queued after it was
                // captured above (progress finalized while this write ran in the background)
                // is not dropped in favour of the older copy.
                //
                // The value-write gate is held across the write, so replacing the key (`remove`,
                // `set_state`, `set_binary`) waits for a write under way, and a write starting
                // after the replacement is skipped instead of reviving the old value.
                let saver = self.data.read().await.metadata_saver.clone();
                let Some(gate) = saver.begin_value_write().await else {
                    eprintln!(
                        "Asset {} was replaced, skipping store write in save_to_store",
                        self.id()
                    );
                    return Ok(SaveOutcome::Skipped);
                };
                let metadata = self
                    .data
                    .read()
                    .await
                    .binary_unchecked()
                    .map(|(_, current)| current)
                    .unwrap_or(metadata);
                let written = store.set(key, &data, &metadata).await;
                drop(gate);
                if written.is_ok() {
                    // Listings that depend on this directory see a new (or rewritten) member.
                    envref
                        .get_asset_manager()
                        .refresh_listing_version(&key.parent())
                        .await;
                }
                written.map(|()| SaveOutcome::Written)
            } else {
                Err(Error::general_error(format!(
                    "Cannot determine key to store asset - {}",
                    self.asset_reference().await
                )))
            }
        } else {
            Err(Error::unexpected_error(format!(
                "Failed to obtain binary value for storing of the asset - {}",
                self.asset_reference().await
            )))
        }
    }

    /// Persists metadata updates to the configured async store.
    /// Used by: `process_service_messages`
    async fn save_metadata_to_store(&self) -> Result<(), Error> {
        let lock = self.data.read().await;
        lock.save_metadata_to_store().await
    }

    /*
    async fn save_metadata_to_store(&self) -> Result<(), Error> {
        let lock = self.data.read().await;

        let envref = lock.try_get_envref()?;
        let metadata = lock.metadata.clone();
        let store = envref.get_async_store();
        let key = lock.recipe.key()?.or(lock.recipe.store_to_key()?);
        drop(lock);
        if let Some(key) = key.as_ref() {
            store.set_metadata(key, &metadata).await
        } else {
            Err(Error::general_error(format!(
                "Cannot determine key to store asset metadata - {}",
                self.asset_reference().await
            )))
        }
    }
    */

    /// Serialize the asset's data into binary form
    /// Data format from the metadata is used
    /// This always serializes the asset, even when binary is available
    /// If data is not available, None is returned
    ///
    /// Reads through `poll_state_any_status`, not `poll_state`, for the reason `save_to_store`
    /// already gives for `binary_unchecked`: **persisting is not a read of the asset's exposed
    /// value.** `poll_state` hides `Status::Expired`, so a gated status here would serialize to
    /// `Ok(None)` and turn a successful persist into "Failed to obtain binary value"
    /// (`SERIALIZE-TO-BINARY-CONSULTS-THE-READ-GATE`).
    async fn serialize_to_binary(&self) -> Result<Option<(Arc<Vec<u8>>, Arc<Metadata>)>, Error> {
        if let Some(data) = self.poll_state_any_status().await {
            let binary = data.as_bytes()?;
            let mut lock = self.data.write().await;
            let arc_binary = Arc::new(binary);
            lock.binary = Some(arc_binary.clone());

            Ok(Some((arc_binary, data.metadata.clone())))
        } else {
            Ok(None)
        }
    }

    /// Subscribes to best-effort asset-change notifications.
    ///
    /// This is a watch receiver: it retains the latest message rather than every
    /// message. Re-read authoritative asset state after each change.
    pub async fn subscribe_to_notifications(&self) -> watch::Receiver<AssetNotificationMessage> {
        let lock = self.data.read().await;
        lock.notification_tx.subscribe()
    }

    /// Get a clone of the service sender for internal control
    pub(crate) async fn service_sender(&self) -> mpsc::UnboundedSender<AssetServiceMessage> {
        let lock = self.data.read().await;
        lock.service_sender()
    }

    /// Requests cancellation of an in-flight asset.
    ///
    /// Only `Submitted`, `Dependencies`, `Processing`, and `Partial` are cancellable; other
    /// statuses return `Ok(())` without change. A `Submitted` asset has not started, so it ends
    /// `Cancelled` at once and its command is never run. Otherwise this is a *request*: the run
    /// stops at its next suspension point and ends `Cancelled`, a command can notice it through
    /// `Context::is_cancelled`, and a run whose command has already returned `Ok` ends ready
    /// and is stored as usual — the request is then dropped. The cancellation error, whose
    /// `query` names this asset, is recorded in the cancelled asset's metadata.
    ///
    /// On native targets this waits for the run to finish for at most five seconds and still
    /// returns `Ok(())` on timeout, whether or not the cancel took effect. On Wasm it returns
    /// after making the request.
    pub async fn cancel(&self) -> Result<(), Error> {
        let cause = self.own_cancellation_cause("cancelled").await;
        let queued = {
            let mut lock = self.data.write().await;
            match lock.status {
                // Not started: claimed under this lock, so no runner can start it in between.
                Status::Submitted => {
                    lock.cancellation.request(cause.clone());
                    lock.mark_cancelled(cause.clone());
                    Some(lock.notification_tx.clone())
                }
                Status::Dependencies | Status::Processing | Status::Partial => {
                    lock.cancellation.request(cause.clone());
                    None
                }
                Status::None
                | Status::Directory
                | Status::Recipe
                | Status::Error
                | Status::Storing
                | Status::Ready
                | Status::Expired
                | Status::Cancelled
                | Status::Source
                | Status::Override
                | Status::Volatile => {
                    // Already finished or not started, nothing to cancel
                    return Ok(());
                }
            }
        };
        if let Some(notification_tx) = queued {
            // In memory only, like every cancellation: no metadata-only entry for a key that
            // holds no value.
            let _ =
                notification_tx.send(AssetNotificationMessage::StatusChanged(Status::Cancelled));
            let _ = notification_tx.send(AssetNotificationMessage::JobFinished);
            return Ok(());
        }

        // Wait for cancellation. Native: a background task may still be processing, so bound
        // the wait with a 5s timeout. Wasm/immediate: evaluation runs inline in the caller's
        // task, so there is nothing running in the background to await — best-effort cancel is
        // already complete, and `tokio::time` is unavailable anyway.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut rx = self.subscribe_to_notifications().await;
            let timeout = tokio::time::Duration::from_secs(5);
            let result = tokio::time::timeout(timeout, async {
                loop {
                    // The watch channel keeps only the latest message, so a finish that a later
                    // log line overwrote is caught by the status.
                    if self.status().await.is_finished() {
                        return Ok(());
                    }
                    let notification = rx.borrow().clone();
                    match notification {
                        AssetNotificationMessage::JobFinished => {
                            return Ok(());
                        }
                        AssetNotificationMessage::StatusChanged(Status::Cancelled) => {
                            return Ok(());
                        }
                        AssetNotificationMessage::Removed => {
                            return Ok(());
                        }
                        _ => {}
                    }
                    if rx.changed().await.is_err() {
                        return Ok(());
                    }
                }
            })
            .await;
            match result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(e),
                Err(_) => Ok(()), // Timeout, but still return Ok
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(())
        }
    }

    /// Returns whether cancellation has been requested for this asset's current run.
    pub async fn is_cancelled(&self) -> bool {
        let lock = self.data.read().await;
        lock.is_cancelled()
    }

    /// The cancellation request shared by this asset and its run's contexts.
    pub(crate) async fn cancellation(&self) -> Arc<CancellationRequest> {
        self.data.read().await.cancellation.clone()
    }

    /// A cancellation error naming this asset: `"Asset <subject> was <verb>"`, with this asset's
    /// key (or query) in the error's `query` field, so it can name the root cause of a cascade.
    pub(crate) async fn own_cancellation_cause(&self, verb: &str) -> Error {
        let lock = self.data.read().await;
        lock.identify_in_error(Error::cancelled(format!(
            "Asset {} was {}",
            lock.expiry_subject(),
            verb
        )))
    }

    /// Finish an in-flight asset as `Cancelled` with `cause`; mirrors [`Self::fail_asset`].
    /// Returns whether it finished the asset (`false`: it had already finished).
    ///
    /// `save_metadata: false` records it in memory only: for a run's own outcome (see
    /// [`Self::fail_asset_with`]) and for an asset whose key someone else is about to write.
    async fn finish_cancelled(&self, cause: Error, save_metadata: bool) -> Result<bool, Error> {
        let notification_tx = {
            let mut lock = self.data.write().await;
            if !lock.mark_cancelled(cause) {
                return Ok(false);
            }
            lock.notification_tx.clone()
        };
        if save_metadata {
            let _ = self.save_metadata_to_store().await;
        }
        let _ = notification_tx.send(AssetNotificationMessage::StatusChanged(Status::Cancelled));
        let _ = notification_tx.send(AssetNotificationMessage::JobFinished);
        Ok(true)
    }

    /// Cancel this asset because it is being replaced (`set`, `set_state`, `remove`). Unlike
    /// [`Self::cancel`], an in-flight asset ends `Cancelled` at once and the result its run
    /// produces later is discarded, so it can overwrite neither the replacement's status nor the
    /// store. A finished asset keeps its status, but nothing more of it is written: a value write
    /// in progress is waited for, a later one is skipped.
    ///
    /// An external [`AssetManager`] calls this in place of `cancel()` when it replaces an asset.
    pub async fn cancel_for_replacement(&self) -> Result<(), Error> {
        // The key's store entry now belongs to the replacement: nothing more is written for this
        // asset — a background value write of a finished run, or a log line its still-running
        // command sends later.
        let saver = self.data.read().await.metadata_saver.clone();
        saver.close().await;
        if is_in_flight(self.status().await) {
            self.discard_run("replaced").await?;
        }
        Ok(())
    }

    /// What the stale-run policy needs to know about this asset, read under one lock: its
    /// status, whether a change of `via` to `new_version` makes its current run stale
    /// ([`AssetData::consumed_stale`]), and when that run started.
    pub(crate) async fn stale_run_facts(
        &self,
        via: &DependencyKey,
        new_version: Option<Version>,
    ) -> StaleRunFacts {
        let lock = self.data.read().await;
        StaleRunFacts {
            status: lock.status,
            consumed: lock.consumed_stale(via, new_version),
            started: lock.run_started,
        }
    }

    /// Detach this run for a replacement: it was superseded by a change to `via` after running
    /// for at least the cancel time window. The run goes on, but nothing more is written for it
    /// (the metadata saver is closed), and finalization ends it `Expired` with
    /// `Direct { StaleDependency { via } }` without persisting, registering or cascading.
    /// Returns `false` when the run had already finished, and then changes nothing.
    pub(crate) async fn detach_for_replacement(&self, via: DependencyKey) -> bool {
        let saver = {
            let mut lock = self.data.write().await;
            if !is_in_flight(lock.status) {
                return false;
            }
            lock.detached = true;
            lock.note_stale_dependency(via.clone());
            let _ = lock.metadata.add_log_entry(LogEntry::warning(format!(
                "Detached: {} changed while this evaluation ran; it finishes as expired and its result is not stored",
                via
            )));
            lock.metadata_saver.clone()
        };
        saver.close().await;
        true
    }

    /// For a cascade that reached this asset through `via` while it runs (`Dependencies`,
    /// `Processing`, `Partial`): if the run consumed `via`, it takes the stale-dependency route
    /// and finishes `Expired`. Returns whether the asset was running (and so is handled here);
    /// `false` leaves it to the ordinary expiry.
    pub(crate) async fn mark_stale_if_running(
        &self,
        via: &DependencyKey,
        new_version: Option<Version>,
    ) -> bool {
        let mut lock = self.data.write().await;
        match lock.status {
            Status::Dependencies | Status::Processing | Status::Partial => {
                if lock.consumed_stale(via, new_version) {
                    lock.note_stale_dependency(via.clone());
                }
                true
            }
            Status::None
            | Status::Recipe
            | Status::Submitted
            | Status::Directory
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Cancelled
            | Status::Source
            | Status::Override
            | Status::Volatile => false,
        }
    }

    /// End this superseded run as `Cancelled` without writing anything more for it, like
    /// [`Self::cancel_for_replacement`] but naming the cause "superseded". The caller has
    /// unmapped it.
    pub(crate) async fn cancel_superseded(&self) -> Result<(), Error> {
        let saver = self.data.read().await.metadata_saver.clone();
        saver.close().await;
        if is_in_flight(self.status().await) {
            self.discard_run("superseded").await?;
        }
        Ok(())
    }

    /// The version of its own recipe the current run read, if it is a keyed run that has
    /// resolved its recipe.
    pub(crate) async fn consumed_recipe_version(&self) -> Option<Version> {
        self.data.read().await.consumed_recipe_version
    }

    /// A detached run that finished leaves its key's detached-run slot.
    async fn release_detached_slot(&self) {
        let Some(key) = self.key().await else {
            return;
        };
        if let Ok(envref) = self.try_get_envref().await {
            if let Some(runs) = envref.get_asset_manager().detached_runs() {
                runs.remove_if(&key, self.id());
            }
        }
    }

    /// Cancel the detached run of this asset's key, now that the key has a valid result.
    async fn cancel_detached_run_of_key(&self) {
        let Some(key) = self.key().await else {
            return;
        };
        if let Ok(envref) = self.try_get_envref().await {
            cancel_detached_run(envref.get_asset_manager().as_ref(), &key).await;
        }
    }

    /// End an in-flight run as `Cancelled` without writing to the store, so its late result is
    /// discarded. The caller writes the key's new entry.
    async fn discard_run(&self, verb: &str) -> Result<(), Error> {
        let cause = self.own_cancellation_cause(verb).await;
        self.cancellation().await.request(cause.clone());
        self.finish_cancelled(cause, false).await?;
        Ok(())
    }

    /// Announce that the manager has removed this asset: the terminal
    /// [`AssetNotificationMessage::Removed`], so a subscriber re-subscribes to whatever replaces
    /// it rather than reading `Cancelled` as a failure.
    ///
    /// Contract for an [`AssetManager`] replacing or removing an asset: call it once, after
    /// [`Self::cancel_for_replacement`] (not `cancel`, which can return while the run is still
    /// active and later overwrite this message), after unmapping the asset, and after the key
    /// shows what replaced it (the new asset mapped, the store written). A subscriber woken by it
    /// then re-subscribes to the replacement rather than to this asset again. Send it when the
    /// replacing write fails as well: the asset is cancelled and unmapped either way, so it has no
    /// further messages to send, and a subscriber's next `get` resolves the key afresh. Nothing is
    /// sent to this asset after it, so it is the last message a subscriber sees. It changes no
    /// state; it only sends the notification.
    pub async fn notify_removed(&self) {
        let lock = self.data.read().await;
        let _ = lock
            .notification_tx
            .send(AssetNotificationMessage::Removed);
    }

    /// Set `title` and/or `description` of the in-memory metadata; `None` leaves a field as it
    /// is. Data, status and version are untouched. Used by [`AssetManager::set_description`],
    /// which checks the status first.
    pub(crate) async fn set_description_fields(
        &self,
        title: Option<String>,
        description: Option<String>,
    ) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        set_metadata_description(&mut lock.metadata, title, description)
    }

    /// Sets `title` and/or `description` from the command producing this asset, except a field
    /// whose value came from the key's resolved recipe, which is kept. `Ok(())` either way.
    /// Used by `Context::set_title` and `Context::set_description`; unlike
    /// [`Self::set_description_fields`] it does not override the recipe.
    /// Whether the resolved recipe declared the title and the description — the fields a
    /// command cannot override (see [`Self::set_description_fields_from_command`]).
    pub(crate) async fn recipe_declared_description(&self) -> (bool, bool) {
        let lock = self.data.read().await;
        (lock.recipe_sets_title, lock.recipe_sets_description)
    }

    pub(crate) async fn set_description_fields_from_command(
        &self,
        title: Option<String>,
        description: Option<String>,
    ) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        let title = title.filter(|_| !lock.recipe_sets_title);
        let description = description.filter(|_| !lock.recipe_sets_description);
        if title.is_none() && description.is_none() {
            return Ok(());
        }
        set_metadata_description(&mut lock.metadata, title, description)
    }

    /// Marks the asset being evaluated volatile, during its run (`Context::set_volatile`).
    ///
    /// The asset is the authority on its volatility: this sets `AssetData::is_volatile` and the
    /// metadata flag under one write lock, so `finalize_status_with_version` finishes the asset
    /// `Volatile` — not reused, stored with a status `try_fast_track` refuses, not a
    /// dependency-graph node. Written directly rather than through the service channel, which is
    /// drained only after the run has settled and would apply it too late
    /// (`specs/design/runtime-volatility/`).
    ///
    /// Idempotent: only the first call logs `reason`. A no-op on an asset that is no longer in
    /// flight, whose status is already final.
    pub(crate) async fn set_volatile_during_run(&self, reason: &str) -> Result<(), Error> {
        // Read before the flag flips: a volatile asset is never a bound owner.
        let owner_key = self.bound_owner_key().await?;
        {
            let mut lock = self.data.write().await;
            if lock.is_volatile || !is_in_flight(lock.status) {
                return Ok(());
            }
            lock.is_volatile = true;
            lock.metadata.set_volatile()?;
            lock.metadata
                .add_log_entry(LogEntry::info(format!("Volatile: {}", reason)))?;
        }
        if let Some(key) = owner_key {
            // While it was the key's owner, its context registered schedule-time edges under the
            // key. A volatile asset is not a graph node, so they go.
            self.try_get_envref()
                .await?
                .get_asset_manager()
                .dependency_manager()
                .remove_dependent_edges(&DependencyKey::from(&key))
                .await;
        }
        Ok(())
    }

    /// Converts this runtime asset to `Override`, preventing recipe re-evaluation.
    ///
    /// For keyed recovery, prefer [`AssetManager::to_override`], which also
    /// coordinates manager reachability and persistence.
    ///
    /// Behavior depends on current status:
    /// - Directory, Source: No change (ignored)
    /// - None, Recipe, Submitted, Dependencies, Processing, Error, Cancelled:
    ///   Cancel if necessary, set value to Value::none(), set status to Override
    /// - Partial, Storing, Expired, Volatile, Ready:
    ///   Keep existing value, set status to Override
    pub async fn to_override(&self) -> Result<(), Error> {
        let mut data = self.data.write().await;

        match data.status {
            // Ignore these - no change
            Status::Directory | Status::Source => {
                // No-op
            }

            // In-progress or failed states: cancel, set to none value, mark Override
            Status::None
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Error
            | Status::Cancelled => {
                // Drop the write lock first: cancel_for_replacement takes it itself.
                drop(data);

                // An in-flight run's late result is discarded rather than overwriting Override.
                // The asset stays the key's, so its metadata saver stays open.
                if is_in_flight(self.status().await) {
                    self.discard_run("overridden").await?;
                }

                // Re-acquire write lock to set Override state
                let mut data = self.data.write().await;

                data.data = Some(Arc::new(E::Value::none()));
                data.binary = None;
                data.status = Status::Override;
                if let Metadata::MetadataRecord(ref mut mr) = data.metadata {
                    mr.status = Status::Override;
                }
            }

            // States with data: keep value, mark Override
            Status::Partial
            | Status::Storing
            | Status::Expired
            | Status::Volatile
            | Status::Ready => {
                data.status = Status::Override;
                if let Metadata::MetadataRecord(ref mut mr) = data.metadata {
                    mr.status = Status::Override;
                }
            }

            // Already Override - no-op (idempotent)
            Status::Override => {
                // No-op
            }
        }

        Ok(())
    }

    /// Expires a `Ready` or `Override` asset and cascades to its dependents.
    ///
    /// `Expired` is idempotent. A `Source` cannot expire because it has no recipe
    /// from which to recover. Other statuses return an error.
    ///
    /// Records `Direct { Explicit }` as the reason; the dependents get
    /// `Cascaded { Explicit, root: this key, via }`.
    pub async fn expire(&self) -> Result<(), Error> {
        self.expire_with_reason(ExpiryReason::Direct {
            cause: ExpiryCause::Explicit,
        })
        .await
    }

    /// [`Self::expire`] with the reason to record. The cascade to dependents carries
    /// `reason.cause()`.
    pub(crate) async fn expire_with_reason(&self, reason: ExpiryReason) -> Result<(), Error> {
        // Key, else query: a keyed asset may record an edge on a pure query asset (by its query
        // `DependencyKey`, as `record_dependency_on_asset` does), so a query asset's dependents
        // must be reached too.
        let dep_key_opt = self.data.read().await.provenance_key();
        let cause = reason.cause().clone();

        let transitioned_to_expired = self.mark_expired_status(reason).await?;

        if transitioned_to_expired {
            if let Some(dep_key) = dep_key_opt {
                let envref = self.try_get_envref().await?;
                let manager = envref.get_asset_manager();
                manager.cascade_expire_dependents(&dep_key, cause).await;
            }
        }

        Ok(())
    }

    /// Flip a `Ready`/`Override` asset to `Expired`, recording `reason`, and persist it.
    ///
    /// The reason is recorded through [`AssetManager::record_expiry`] **under the same `data`
    /// write lock** that flips the status and **before** the metadata is cloned for persistence,
    /// so no reader sees `Expired` without its reason and the stored copy carries both. Only the
    /// transition records: an asset already `Expired` keeps the reason it has.
    async fn mark_expired_status(&self, reason: ExpiryReason) -> Result<bool, Error> {
        // The same recorded key `save_to_store` writes under. Before this change these were two
        // independent derivations with opposite precedence.
        let owner_key = self.key().await;
        let mut lock = self.data.write().await;
        let mut transitioned_to_expired = false;
        let result = match lock.status {
            Status::Ready | Status::Override => {
                lock.status = Status::Expired;
                transitioned_to_expired = true;
                if let Metadata::MetadataRecord(ref mut mr) = lock.metadata {
                    mr.status = Status::Expired;
                }
                // Manager and subject come from the guard: `AssetRef::get_envref` and `key`
                // take this same lock.
                lock.record_expiry(&reason);
                let _ = lock.notification_tx.send(AssetNotificationMessage::Expired);
                Ok(())
            }
            Status::Expired => Ok(()),
            Status::Source => Err(expire_refusal(
                owner_key.as_ref(),
                Status::Source,
                "Cannot expire Source asset (no recipe to recover)".to_string(),
            )),
            Status::None
            | Status::Directory
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Error
            | Status::Storing
            | Status::Cancelled
            | Status::Volatile => Err(expire_refusal(
                owner_key.as_ref(),
                lock.status,
                format!("Cannot expire asset in state {:?}", lock.status),
            )),
        };
        // WP-3: for a KEYED asset, persist the Expired status to the store too. Without this,
        // a subsequent store-load (`try_fast_track`) after this in-memory entry is evicted would
        // find the store's metadata still saying `Ready`/`Override` and serve the stale bytes
        // right back, defeating "expired keyed assets are always a cache miss" for any access
        // that happens after eviction. Collected while still holding the lock; the store write
        // itself happens after dropping it.
        let persist_info = if transitioned_to_expired {
            owner_key.map(|key| (key, lock.metadata.clone(), lock.try_get_envref()))
        } else {
            None
        };
        drop(lock);

        if let Some((key, metadata, envref)) = persist_info {
            // Teardown: the in-memory status is `Expired`, but there is no store to persist it to.
            let store = envref?.get_async_store();
            // Only rewrite metadata for a key the store already has. A value that was never
            // persisted (e.g. `PersistenceStatus::NonSerializable`) has no store entry to
            // invalidate, and `set_metadata` on a missing key would otherwise create a phantom
            // metadata-only entry — breaking "nothing is written to the store" for that case.
            let already_persisted = store.contains(&key).await.unwrap_or(false);
            if already_persisted {
                if let Err(e) = store.set_metadata(&key, &metadata).await {
                    eprintln!(
                        "Asset {} mark_expired_status(): failed to persist Expired status to store: {}",
                        self.id(),
                        e
                    );
                }
            }
        }

        result.map(|_| transitioned_to_expired)
    }

    /// Expire this asset alone, recording `reason`; the caller owns the cascade (if any).
    ///
    /// Contract for an [`AssetManager`] implementation: this does not touch the dependency graph
    /// and does not remove the asset from the manager's maps. It sets `Expired` with `reason`,
    /// calls [`AssetManager::record_expiry`] itself (under the asset's data lock, so the manager
    /// must not call it again), and persists the expired metadata of a stored keyed asset. The
    /// manager's own `expire` / `expire_dependents` machinery calls it for each asset the graph
    /// reports.
    pub async fn expire_without_cascade(&self, reason: ExpiryReason) -> Result<(), Error> {
        self.mark_expired_status(reason).await.map(|_| ())
    }

    /// Returns the resolved expiration time.
    pub async fn expiration_time(&self) -> ExpirationTime {
        self.data.read().await.expiration_time.clone()
    }

    /// Sets the resolved expiration time without scheduling a monitor entry.
    pub async fn set_expiration_time(&self, et: ExpirationTime) {
        let mut lock = self.data.write().await;
        lock.expiration_time = et;
    }

    /// Returns whether the current status is `Expired`.
    pub async fn is_expired(&self) -> bool {
        self.data.read().await.status == Status::Expired
    }

    /// Returns whether this asset is volatile: flagged before evaluation, or volatile as a
    /// final status.
    ///
    /// A volatile asset is never owned by an asset manager and is never reused — see
    /// [`AssetManager::owned_key_asset`].
    ///
    /// Deliberately does **not** consult [`Metadata::is_volatile`], which is also true for an
    /// `Override` entry whose stored metadata carries the flag. That is the user-supplied
    /// override, and it must stay reusable.
    pub async fn is_volatile(&self) -> bool {
        let lock = self.data.read().await;
        lock.is_volatile || lock.status == Status::Volatile
    }

    /// Schedule automatic expiration via the centralized expiration monitor.
    /// Routes through `envref` to `DefaultAssetManager::track_expiration`.
    /// Only `ExpirationTime::At(_)` is tracked; Never/Immediately are no-ops.
    pub(crate) async fn schedule_expiration(&self, expiration_time: &ExpirationTime) {
        if let ExpirationTime::At(_) = expiration_time {
            let envref = self.get_envref().await;
            envref
                .get_asset_manager()
                .track_expiration(self, expiration_time);
        }
    }

    /// Waits for and returns a state exposed by the asset.
    ///
    /// Evaluation must already have been started by an [`AssetManager`]; otherwise
    /// this can wait indefinitely. Error and cancelled terminal states are exposed
    /// as no-value states with diagnostic metadata. If the asset expires while
    /// waiting, this returns an error.
    pub async fn get(&self) -> Result<State<E::Value>, Error> {
        if let Some(state) = self.poll_state().await {
            return Ok(state);
        }

        // Pre-wait expiry check. `poll_state` hides expired data, so without this an
        // already-expired asset would subscribe below and wait for a notification that has
        // already been sent and will not come again. This mirrors `get_binary`, and matches the
        // error this method already returns when expiry is observed *while* waiting.
        let status = self.status().await;
        if status.read_exposure() == ReadExposure::Expired {
            return Err(self.expired_read_error(status).await);
        }

        // Subscribe to notifications before starting evaluation
        let mut rx = self.subscribe_to_notifications().await;

        // Wait for either notifications or run completion

        loop {
            // Notification channels are lossy wrt intermediate states (watch keeps only latest).
            // Always check authoritative asset state first to avoid waiting forever if
            // ValueProduced was overwritten by a later progress/log notification.
            if let Some(state) = self.poll_state().await {
                return Ok(state);
            }

            let notification = rx.borrow().clone();
            match notification {
                AssetNotificationMessage::ValueProduced => {
                    if let Some(state) = self.poll_state().await {
                        return Ok(state);
                    }
                }
                // The notification CONTENT is no longer matched for terminal decisions: a failed
                // asset now has a terminal error-state that poll_state() returns as Ok(...). This
                // arm is a pure wake-up, so an overwritten ErrorOccurred cannot lose the error.
                AssetNotificationMessage::ErrorOccurred(_) => {}
                AssetNotificationMessage::Initial => {}
                AssetNotificationMessage::StatusChanged(_) => {}
                AssetNotificationMessage::PrimaryProgressUpdated(_) => {}
                AssetNotificationMessage::SecondaryProgressUpdated(_) => {}
                AssetNotificationMessage::LogMessage => {}
                AssetNotificationMessage::JobSubmitted => {}
                AssetNotificationMessage::JobStarted => {}
                AssetNotificationMessage::JobFinished => {
                    if let Some(state) = self.poll_state().await {
                        return Ok(state);
                    } else {
                        return Err(Error::unexpected_error(
                            "Asset finished but no data available".to_owned(),
                        ));
                    }
                }
                AssetNotificationMessage::Expired => {
                    return Err(Error::general_error(
                        "Asset expired while waiting for data".to_owned(),
                    ));
                }
                AssetNotificationMessage::Removed => {
                    // Re-poll first: the removal cancelled the asset, and its cancelled state is
                    // what a waiter got before `Removed` existed.
                    if let Some(state) = self.poll_state().await {
                        return Ok(state);
                    }
                    return Err(Error::general_error(
                        "Asset was removed while waiting for data".to_owned(),
                    ));
                }
            }
            rx.changed().await.map_err(|e| {
                Error::general_error(format!("Failed to receive notification: {}", e))
            })?;
        }
    }

    /// Returns a serialized representation and its matching metadata.
    ///
    /// A cached binary is returned immediately. Otherwise this waits through
    /// [`Self::get`] and serializes the value. The binary and metadata are returned
    /// together to preserve their association.
    pub async fn get_binary(&self) -> Result<(Arc<Vec<u8>>, Arc<Metadata>), Error> {
        // Consult the status BEFORE short-circuiting on cached bytes. Without this, an expired
        // asset returns stale bytes; and with the gate but without the check, it would fall
        // through to `get()` and block on a notification that is never coming.
        let (exposure, status) = {
            let lock = self.data.read().await;
            (lock.status.read_exposure(), lock.status)
        };
        match exposure {
            ReadExposure::Expired => return Err(self.expired_read_error(status).await),
            ReadExposure::MetadataOnly => return Err(self.no_binary_error(status).await),
            ReadExposure::Value | ReadExposure::Pending => {}
        }

        if let Some(b) = self.poll_binary().await {
            return Ok(b);
        }
        self.get().await?;
        // The wait may have finished into a status with no binary — re-derive rather than assume.
        let status = self.status().await;
        match status.read_exposure() {
            ReadExposure::Expired => return Err(self.expired_read_error(status).await),
            ReadExposure::MetadataOnly => return Err(self.no_binary_error(status).await),
            ReadExposure::Value | ReadExposure::Pending => {}
        }
        if let Some(b) = self.poll_binary().await {
            Ok(b)
        } else {
            if let Some(b) = self.serialize_to_binary().await? {
                Ok(b)
            } else {
                Err(Error::unexpected_error("Failed to get binary".to_owned()))
            }
        }
    }

    /// The error reported when a normal read meets `Status::Expired`.
    ///
    /// Shared by [`Self::get`] and [`Self::get_binary`] so the two report the identical condition
    /// identically — the symmetry rule as a caller experiences it.
    async fn expired_read_error(&self, status: Status) -> Error {
        let _ = status;
        Error::general_error(format!(
            "Asset {} is expired; use get_any_status or get_binary_any_status to read retained \
             data, or to_override to accept it",
            self.asset_reference().await
        ))
    }

    /// The error reported when a binary read meets a status that has no binary representation.
    ///
    /// `Error` reuses the asset's own recorded failure so the traceback survives; `Cancelled` and
    /// `Directory` record none, so one is constructed. They are separate arms despite sharing a
    /// `ReadExposure` precisely because of that difference.
    async fn no_binary_error(&self, status: Status) -> Error {
        match status {
            Status::Error => {
                let state = self.poll_state().await;
                match state.and_then(|s| s.value_error()) {
                    Some(e) => e,
                    None => Error::general_error(format!(
                        "Asset {} failed; no binary representation",
                        self.asset_reference().await
                    )),
                }
            }
            // The recorded cancellation (its `query` names the root cause), else a fresh one.
            Status::Cancelled => match self.stored_error().await {
                Some(cause) if cause.is_cancelled() => cause,
                Some(_) | None => Error::cancelled(format!(
                    "Asset {} was cancelled; no binary representation",
                    self.asset_reference().await
                )),
            },
            Status::Directory => Error::general_error(format!(
                "Asset {} is a directory; no binary representation",
                self.asset_reference().await
            )),
            Status::None
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Storing
            | Status::Expired
            | Status::Ready
            | Status::Source
            | Status::Override
            | Status::Volatile => Error::unexpected_error(format!(
                "Asset {} has status {:?}, which has a binary representation; \
                 no_binary_error should not have been called",
                self.asset_reference().await,
                status
            )),
        }
    }

    /// Returns the current authoritative status.
    ///
    /// A closure asset whose dropped inline run was only marked abandoned is ended here first, so
    /// an observer that follows the asset by notifications and `status` sees it `Cancelled`.
    pub async fn status(&self) -> Status {
        self.repair_abandoned_closure_run().await;
        let lock = self.data.read().await;
        lock.status
    }

    /// set status
    pub(crate) async fn set_status(&self, status: Status) -> Result<(), Error> {
        let mut lock = self.data.write().await;
        lock.set_status(status)
    }

    /// Returns the currently exposed state without waiting.
    ///
    /// Expired data is intentionally hidden; use
    /// [`Self::poll_state_any_status`] for explicit recovery.
    pub async fn poll_state(&self) -> Option<State<E::Value>> {
        self.repair_abandoned_closure_run().await;
        let lock = self.data.read().await;
        lock.poll_state()
    }

    /// A closure asset whose dropped inline run could not take the lock to end itself is ended
    /// here, by the next reader: nobody else will ever claim it (see `InlineRunClaim::drop`).
    async fn repair_abandoned_closure_run(&self) {
        let abandoned = {
            let lock = self.data.read().await;
            lock.runs_closure
                && is_in_flight(lock.status)
                && lock.inline_run_abandoned.load(Ordering::Acquire)
        };
        if abandoned {
            let mut lock = self.data.write().await;
            if lock.inline_run_abandoned.swap(false, Ordering::AcqRel) {
                lock.cancel_dropped_closure_run();
            }
        }
    }

    /// Polls state while also allowing retained `Expired` data.
    pub async fn poll_state_any_status(&self) -> Option<State<E::Value>> {
        let lock = self.data.read().await;
        lock.poll_state_any_status()
    }

    /// Returns any currently exposed state without waiting for notifications.
    ///
    /// This is an alias for [`Self::poll_state_any_status`].
    pub async fn get_any_status(&self) -> Option<State<E::Value>> {
        self.poll_state_any_status().await
    }

    /// Attempts to poll state without waiting for the asset lock.
    ///
    /// Returns `None` if state is unavailable or the read lock cannot be acquired
    /// immediately. Expired data remains hidden.
    pub fn try_poll_state(&self) -> Option<State<E::Value>> {
        if let Ok(lock) = self.data.try_read() {
            lock.poll_state()
        } else {
            None
        }
    }

    /// Returns cached binary data and its metadata without waiting.
    ///
    /// Expired data is intentionally hidden, exactly as in [`Self::poll_state`]; use
    /// [`Self::poll_binary_any_status`] or [`Self::get_binary_any_status`] for explicit recovery.
    pub async fn poll_binary(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        let lock = self.data.read().await;
        lock.poll_binary()
    }

    /// Polls cached binary while also allowing retained `Expired` data.
    ///
    /// Reports only what is cached — see [`Self::get_binary_any_status`] to materialise bytes from
    /// a retained value.
    pub async fn poll_binary_any_status(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        let lock = self.data.read().await;
        lock.poll_binary_any_status()
    }

    /// Recovery read for binary data: returns retained bytes regardless of status, serializing
    /// from the retained value when nothing is cached.
    ///
    /// This is the binary twin of [`Self::get_any_status`], but **not** a mere alias for
    /// [`Self::poll_binary_any_status`] the way `get_any_status` aliases `poll_state_any_status`.
    /// A retained value needs no materialising, so the state side can alias; bytes do. Since
    /// `AssetData::binary` is populated at two sites and cleared at roughly ten, an expired asset
    /// commonly retains its value and no bytes at all — and that is precisely when a caller needs
    /// recovery, so returning `None` there would make the escape hatch useless.
    ///
    /// `Ok(None)` means nothing is retained; `Err` means retained but not serializable.
    pub async fn get_binary_any_status(
        &self,
    ) -> Result<Option<(Arc<Vec<u8>>, Arc<Metadata>)>, Error> {
        if let Some(binary) = self.poll_binary_any_status().await {
            return Ok(Some(binary));
        }
        // Only a value-bearing or retained-expired state can be serialized. `poll_state_any_status`
        // also returns a metadata-only sentinel for Directory/Error/Cancelled, and serializing that
        // is wrong in two different ways: `Error` would surface the recorded value error as if
        // serialization had failed, while `Cancelled` and `Directory` have no value error and would
        // fabricate bytes from a `none` value. Those statuses have no binary representation at all,
        // so the answer is `Ok(None)` — matching the manager's store-backed path, which already
        // declines them via `has_data()`.
        let (exposure, state) = {
            let lock = self.data.read().await;
            (lock.status.read_exposure(), lock.poll_state_any_status())
        };
        match exposure {
            ReadExposure::Value | ReadExposure::Expired => {}
            ReadExposure::MetadataOnly | ReadExposure::Pending => return Ok(None),
        }
        let Some(state) = state else {
            return Ok(None);
        };
        let binary = Arc::new(state.as_bytes()?);
        {
            let mut lock = self.data.write().await;
            lock.binary = Some(binary.clone());
        }
        Ok(Some((binary, state.metadata.clone())))
    }

    /// Attempts to poll cached binary data without waiting for the asset lock.
    ///
    /// Returns `None` if the lock cannot be acquired immediately, or if the status does not permit
    /// exposing the bytes. Expired data remains hidden.
    pub fn try_poll_binary(&self) -> Option<(Arc<Vec<u8>>, Arc<Metadata>)> {
        if let Ok(lock) = self.data.try_read() {
            lock.poll_binary()
        } else {
            None
        }
    }

    /// Set the asset value.
    /// Updates the value and publishes asset lifecycle notifications to subscribers and persists the value in store (if possible).
    /// This is not a public method and should not be used outside the core.
    /// Only certain assets are allowed to be set (overriden) by the user.
    /// Use AssetManager::set_state instead.
    #[cfg(test)]
    pub(crate) async fn set_value(&self, value: <E as Environment>::Value) -> Result<(), Error> {
        // TODO: Remove?
        eprintln!("Setting value for asset {}", self.id());
        let mut lock = self.data.write().await;
        lock.metadata
            .with_type_identifier(value.identifier().to_string());
        lock.metadata.with_type_name(value.type_name().to_string());
        lock.data = Some(Arc::new(value));
        lock.binary = None; // Invalidate binary
        if lock.is_volatile {
            lock.status = Status::Volatile;
            if let Metadata::MetadataRecord(ref mut mr) = lock.metadata {
                mr.status = Status::Volatile;
                mr.is_volatile = true;
            }
        } else {
            lock.set_status(Status::Ready)?;
        }
        let _ = lock
            .notification_tx
            .send(AssetNotificationMessage::ValueProduced);
        let save_in_background = lock.save_in_background;
        lock.service_sender()
            .send(AssetServiceMessage::JobFinishing)
            .map_err(|e| {
                Error::general_error(format!("Failed to send JobFinishing message: {}", e))
            })?;
        drop(lock);
        self.persist_with_status_tracking(save_in_background).await;
        Ok(())
    }

    /// The single "asset failed" routine. Puts the asset into a terminal `Status::Error`,
    /// **preserving** the metadata audit trail (log, query, type info) via `metadata.with_error`
    /// (NOT `Metadata::from_error`, which replaces the record). Clears data and binary, records
    /// the typed error, and notifies subscribers once.
    ///
    /// Only an in-flight asset is failed, once: a finished asset (already failed, cancelled,
    /// ready or replaced) keeps its status and the first outcome. Returns whether it finalized.
    ///
    /// A cancellation error (`ErrorType::Cancelled`) is not a failure: the asset ends
    /// `Cancelled` with the error recorded as its cause (see [`Self::finish_cancelled`]).
    pub(crate) async fn fail_asset(&self, error: Error) -> Result<bool, Error> {
        self.fail_asset_with(error, true).await
    }

    /// [`Self::fail_asset`]; `save_metadata: false` records the outcome in memory only. A run's
    /// own failure or cancellation is recorded that way: writing it would leave a metadata-only
    /// entry for a key that holds no value (`METADATA-ONLY-ENTRY-RELOADS-AS-CORRUPTED`).
    async fn fail_asset_with(&self, error: Error, save_metadata: bool) -> Result<bool, Error> {
        if error.is_cancelled() {
            return self.finish_cancelled(error, save_metadata).await;
        }
        let notification_tx = {
            let mut lock = self.data.write().await;
            if !is_in_flight(lock.status) {
                return Ok(false); // already finished; keep the first outcome
            }
            lock.data = None;
            lock.binary = None;
            lock.status = Status::Error;
            lock.metadata.with_error(error.clone());
            // The value was just cleared, so the type it reports becomes the none type rather
            // than the type this asset was going to produce.
            retype_as_none::<E>(&mut lock.metadata);
            let _ = lock.metadata.set_status(Status::Error);
            // A run's progress is finalized before its failure is recorded, and the finished bar
            // keeps the command's own last message; only an unfinalized bar is closed here.
            if !lock.progress_finalized {
                lock.metadata
                    .set_primary_progress(&ProgressEntry::done("Error".to_string()));
            }
            lock.notification_tx.clone()
        };
        if save_metadata {
            // A persistence hiccup here must not mask the computed error, so ignore its result.
            let _ = self.save_metadata_to_store().await;
        }
        let _ = notification_tx.send(AssetNotificationMessage::ErrorOccurred(error));
        let _ = notification_tx.send(AssetNotificationMessage::JobFinished);
        Ok(true)
    }

    /// Sets an error state for the asset, with the provided error information.
    /// Delegates to the unified [`Self::fail_asset`] routine (metadata-preserving).
    pub(crate) async fn set_error(&self, error: Error) -> Result<(), Error> {
        self.fail_asset(error).await.map(|_| ())
    }
}

impl<E: Environment> WeakAssetRef<E> {
    /// Get the unique id of the asset.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Try to upgrade to a strong [AssetRef].
    pub fn upgrade(&self) -> Option<AssetRef<E>> {
        self.data
            .upgrade()
            .map(|data| AssetRef { id: self.id, data })
    }
}

/// Who asks for a non-keyed query asset, which decides the caching strategy it is created under
/// (`specs/design/plan-policy/`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum QueryAssetOrigin {
    /// A top-level (ad-hoc) request: the manager's `query_cache_strategy`.
    TopLevel,
    /// A dependency of an asset — a predecessor boundary, a link, a `context.evaluate` — created
    /// under its creator's strategy.
    Dependency(CacheStrategy),
}

/// Whether a new non-keyed query asset is registered for reuse, and with which strategy.
///
/// Read from the query's own plan, which the manager builds anyway to learn its volatility:
/// a result whose last command declares `cached: false` is never registered; otherwise a
/// top-level query needs a strategy that keeps its result, and a dependency one that keeps
/// intermediates. An asset that already exists is reused whatever this says.
pub(crate) struct QueryRetention {
    register: bool,
    /// Written into the new asset's recipe: the creator's strategy for a dependency, so that
    /// the boundary's own boundaries follow it; `None` for a top-level query, which then reads
    /// the manager default.
    recorded: Option<CacheStrategy>,
    /// The log line of an asset that is not registered.
    reason: String,
}

impl QueryRetention {
    pub(crate) fn decide(origin: QueryAssetOrigin, query_strategy: CacheStrategy, plan: &crate::plan::Plan) -> Self {
        let (strategy_keeps, recorded, why) = match origin {
            QueryAssetOrigin::TopLevel => (
                query_strategy.keeps_result(),
                None,
                format!("the query cache strategy '{query_strategy}' keeps no result"),
            ),
            QueryAssetOrigin::Dependency(creator) => (
                creator.keeps_intermediates(),
                Some(creator),
                format!(
                    "it was created under cache strategy '{creator}', which keeps no intermediates"
                ),
            ),
        };
        match &plan.uncached_by {
            Some(command) => QueryRetention {
                register: false,
                recorded,
                reason: format!(
                    "Not cached for reuse: command '{}/{}/{}' declares cached: false",
                    command.realm, command.namespace, command.name
                ),
            },
            None => QueryRetention {
                register: strategy_keeps,
                recorded,
                reason: format!("Not cached for reuse: {why}"),
            },
        }
    }

    pub(crate) fn registers(&self) -> bool {
        self.register
    }

    /// The recipe a new asset for `query` is constructed with.
    pub(crate) fn recipe(&self, query: &Query) -> Recipe {
        let mut recipe: Recipe = query.into();
        recipe.cached = self.recorded;
        recipe
    }

    /// A fresh asset registered nowhere, its metadata saying so and why.
    pub(crate) async fn unregistered<E: Environment>(
        &self,
        id: u64,
        query: &Query,
        envref: EnvRef<E>,
    ) -> AssetRef<E> {
        let asset = AssetRef::new_from_recipe(id, self.recipe(query), None, envref);
        mark_unregistered(&asset, &self.reason).await;
        asset
    }
}

/// Records on a fresh asset that it is not registered for reuse: `cached: Some(false)` in its
/// metadata (so `AssetInfo` shows it) and the reason in its log.
pub(crate) async fn mark_unregistered<E: Environment>(asset: &AssetRef<E>, reason: &str) {
    let mut data = asset.data.write().await;
    if let Metadata::MetadataRecord(record) = &mut data.metadata {
        record.cached = Some(false);
        record.info(reason);
    }
}

/// Evaluation mode of a manager, not of an individual asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalMode {
    /// Ordinary get/apply operations schedule work on a background `JobQueue`.
    Queued,
    /// Ordinary get/apply operations run in the caller's task before returning.
    Inline,
}

/// Registers every command's metadata and implementation version into the dependency manager.
///
/// Synchronous, and used by [`AssetManager::start`]. It replaced an async equivalent that existed
/// only because `DependencyManager::register_version` awaits `scc`'s async entry API; the work
/// itself is uncontended in-memory map writes, which is what lets environment construction stay
/// synchronous.
///
/// Returns the dependency keys whose stored version *changed*. At first startup the version map is
/// empty, so every key inserts vacant and the result is empty — which is what makes synchronous
/// startup correct: nothing can need a cascade before anything has been registered. A later call
/// through [`AssetManager::refresh_command_versions`] can return a non-empty list, and applying it
/// is the caller's job because cascade expiration is asynchronous.
pub(crate) fn load_command_versions_sync<E: Environment>(
    dm: &crate::dependencies::DependencyManager<E>,
    cmr: &crate::command_metadata::CommandMetadataRegistry,
) -> Vec<crate::metadata::DependencyKey> {
    let mut changed = Vec::new();
    for cmd in &cmr.commands {
        let ck = cmd.key();
        if !cmd.metadata_version.is_unknown() {
            let key = crate::metadata::DependencyKey::for_command_metadata(&ck);
            if dm.register_version_sync(&key, cmd.metadata_version) {
                changed.push(key);
            }
        }
        if !cmd.impl_version.is_unknown() {
            let key = crate::metadata::DependencyKey::for_command_implementation(&ck);
            if dm.register_version_sync(&key, cmd.impl_version) {
                changed.push(key);
            }
        }
    }
    changed
}

/// Apply the stale-run policy to `asset`, the mapped asset of `key`, which an expiry cascade
/// reached through `via` (`specs/design/cancel-superseded-evaluations/`).
///
/// - Not started (`None`, `Recipe`, `Submitted`): left alone. It resolves its recipe and reads
///   its inputs when it starts, so it computes from the current ones; cancelling it would only
///   cost its place in the queue.
/// - Running, and its run consumed `via` at a version this change replaces
///   ([`AssetData::consumed_stale`]): it is superseded. Unmapped first, so the next `get`
///   starts a run with the current recipe and inputs; then cancelled if it started less than the
///   manager's cancel time window ago, if the manager keeps no detached runs, or if `key` already
///   has a detached run (at most two runs per key); otherwise detached, to finish `Expired`
///   without writing.
/// - Running, but `via` not consumed (an edge left by an earlier run, or an input not read
///   yet): left alone; it reads the current value when it gets there.
/// - Finished: expired as before ([`AssetRef::expire_without_cascade`]).
///
/// Subscribers of an unmapped asset get [`AssetNotificationMessage::Removed`]. Never takes
/// `key_mutation_lock`: a cascade may run under it. Failures are reported on stderr and
/// otherwise ignored, as the cascade's refusals always were.
async fn supersede_key_asset<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    key: &Key,
    asset: AssetRef<E>,
    via: &DependencyKey,
    new_version: Option<Version>,
    reason: ExpiryReason,
) {
    let facts = asset.stale_run_facts(via, new_version).await;
    let detach = match facts.status {
        // Not started: it resolves its recipe and reads its inputs when it starts, so it will
        // compute from the current ones. Left in the queue.
        Status::None | Status::Recipe | Status::Submitted => return,
        Status::Dependencies | Status::Processing | Status::Partial => {
            if !facts.consumed {
                return;
            }
            let old_enough = match facts.started {
                Some(started) => {
                    let age = chrono::Utc::now().signed_duration_since(started);
                    age.to_std()
                        .map(|age| age >= manager.stale_run_cancel_window())
                        .unwrap_or(false)
                }
                None => false,
            };
            old_enough
                && manager
                    .detached_runs()
                    .map(|runs| !runs.has(key))
                    .unwrap_or(false)
        }
        Status::Directory
        | Status::Error
        | Status::Storing
        | Status::Ready
        | Status::Expired
        | Status::Cancelled
        | Status::Source
        | Status::Override
        | Status::Volatile => {
            let _ = asset.expire_without_cascade(reason).await;
            return;
        }
    };
    if !manager.remove_key_asset_if(key, asset.id()).await {
            // Replaced in between: the asset now mapped is someone else's run.
        return;
    }
    let detached = if detach {
        let detached = asset.detach_for_replacement(via.clone()).await;
        if detached {
            match manager.detached_runs() {
                Some(runs) => {
                    if !runs.try_insert(key, asset.clone()) {
                        // Lost a race for the key's one detached slot: cancel instead.
                        if let Err(e) = asset.cancel_superseded().await {
                            eprintln!("Cancelling superseded run of {} failed: {}", key, e);
                        }
                    }
                }
                None => {}
            }
        }
        detached
    } else {
        false
    };
    if !detached {
        if let Err(e) = asset.cancel_superseded().await {
            eprintln!("Cancelling superseded run of {} failed: {}", key, e);
        }
    }
    if let Ok(envref) = manager.try_get_envref() {
        // A stored copy from before this run must not be served in its place.
        expire_stored_copy(manager, envref.get_async_store(), key, &reason).await;
    }
    asset.notify_removed().await;
}

/// Whether `cause` is new content at the root (`Updated`, `UpdatedInStore`): the changes that
/// supersede a running dependent. The others (a deadline, an explicit expiry, an audit, a stale
/// dependency, a removal) keep the stale-dependency policy for a running dependent — it finishes
/// `Expired` — so a dependency whose freshness window is shorter than its dependent's run cannot
/// cancel that run over and over.
fn is_content_change(cause: &ExpiryCause) -> bool {
    match cause {
        ExpiryCause::Updated { .. } | ExpiryCause::UpdatedInStore { .. } => true,
        ExpiryCause::Deadline { .. }
        | ExpiryCause::Explicit
        | ExpiryCause::Audit { .. }
        | ExpiryCause::StaleDependency { .. }
        | ExpiryCause::Removed => false,
    }
}

/// The new version of `via` that `cause` carries, when `via` is the cascade's root (the key the
/// change happened to); `None` when the cause carries none or `via` is further down the chain.
fn changed_version(
    cause: &ExpiryCause,
    via: &DependencyKey,
    root: Option<&DependencyKey>,
) -> Option<Version> {
    if root != Some(via) {
        return None;
    }
    match cause {
        ExpiryCause::Updated { version } => Some(*version),
        ExpiryCause::UpdatedInStore { actual } => Some(*actual),
        ExpiryCause::Deadline { .. }
        | ExpiryCause::Explicit
        | ExpiryCause::Audit { .. }
        | ExpiryCause::StaleDependency { .. }
        | ExpiryCause::Removed => None,
    }
}

/// Cancel `key`'s detached run, if any: the key has a valid result or a new value
/// (`cancel-superseded-evaluations` AC-6), so the stale run can no longer be of use.
pub(crate) async fn cancel_detached_run<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    key: &Key,
) {
    let Some(run) = manager.detached_runs().and_then(|runs| runs.take(key)) else {
        return;
    };
    if let Err(e) = run.cancel_superseded().await {
        eprintln!("Cancelling the detached run of {} failed: {}", key, e);
    }
}

/// Mark the stored copy of `key` `Expired`, for a key the dependency graph expired while no
/// registered asset held it (see [`AssetManager::expire_dependencies_result`]).
///
/// The same transition `AssetRef::mark_expired_status` makes and persists for a registered asset:
/// only `Ready` and `Override` become `Expired`; anything else is left alone — `Source` has no
/// recipe to recover from, and every other status is already not reusable. A key the store does
/// not hold is not written, so no phantom metadata-only entry is created. Failures are reported on
/// stderr and otherwise ignored, as the in-memory path does.
///
/// `reason` is recorded through `manager`'s [`AssetManager::record_expiry`] on the metadata read
/// here, after the status change and before `set_metadata`, so the stored copy carries both.
async fn expire_stored_copy<E: Environment, M: AssetManager<E> + ?Sized>(
    manager: &M,
    store: Arc<dyn crate::store::AsyncStore>,
    key: &Key,
    reason: &ExpiryReason,
) {
    if !store.contains(key).await.unwrap_or(false) {
        return;
    }
    let mut metadata = match store.get_metadata(key).await {
        Ok(metadata) => metadata,
        Err(e) => {
            eprintln!("Cannot read stored metadata of {} to expire it: {}", key, e);
            return;
        }
    };
    match metadata.status() {
        Status::Ready | Status::Override => {}
        Status::None
        | Status::Directory
        | Status::Recipe
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial
        | Status::Error
        | Status::Storing
        | Status::Expired
        | Status::Source
        | Status::Cancelled
        | Status::Volatile => return,
    }
    let result = match metadata.set_status(Status::Expired) {
        Ok(()) => {
            manager.record_expiry(&mut metadata, &key.to_string(), reason);
            store.set_metadata(key, &metadata).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        eprintln!("Failed to persist Expired status of stored {}: {}", key, e);
    }
}

/// The `StatusConflict` refusal of `AssetRef::expire`, keyed when the asset has a key.
fn expire_refusal(key: Option<&Key>, status: Status, message: String) -> Error {
    match key {
        Some(key) => Error::status_conflict(key, status, "expire"),
        None => Error::from_error(ErrorType::StatusConflict, message),
    }
}

/// Set `title` and/or `description` on a metadata document; `None` leaves a field unchanged.
fn set_metadata_description(
    metadata: &mut Metadata,
    title: Option<String>,
    description: Option<String>,
) -> Result<(), Error> {
    match metadata {
        Metadata::MetadataRecord(record) => {
            if let Some(title) = title {
                record.title = title;
            }
            if let Some(description) = description {
                record.description = description;
            }
            Ok(())
        }
        Metadata::LegacyMetadata(_) => Err(Error::from_error(
            ErrorType::NotSupported,
            "Cannot set the title or description of legacy metadata".to_string(),
        )),
    }
}

/// The primary progress a finished run leaves (`ASSETS.md` §Progress after completion): `None`
/// when progress never started, the command's own entry when it is already done, otherwise a
/// done entry carrying the last message. Independent of the final status: any finish counts.
fn finished_progress(last: &ProgressEntry) -> Option<ProgressEntry> {
    if last.is_off() {
        None
    } else if last.is_done() {
        Some(last.clone())
    } else {
        Some(ProgressEntry::done(last.message.clone()))
    }
}

/// The status a supplied value is written with (`set_binary`, `set_state`, both managers).
///
/// `Some` when the supplied status decides it — `Expired` and `Error` are kept. `None` when it
/// depends on whether the key has a recipe; then [`written_status_with_recipe`] decides. Split in
/// two so the caller looks the recipe up only when it is needed, without a default match arm.
fn written_status(supplied: Status) -> Option<Status> {
    match supplied {
        Status::Expired => Some(Status::Expired),
        Status::Error => Some(Status::Error),
        Status::None
        | Status::Directory
        | Status::Recipe
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial
        | Status::Storing
        | Status::Ready
        | Status::Cancelled
        | Status::Source
        | Status::Override
        | Status::Volatile => None,
    }
}

/// Whether a recipe *recomputes* `key`: the provider has a recipe for it that is not a source
/// declaration ([`Recipe::is_source_declaration`]). A source recipe only names stored data, so
/// for the status of that data the key behaves as if it had no recipe: written data is `Source`,
/// never `Override`, and a file with no metadata is never mistaken for a computed value.
async fn recipe_recomputes<E: Environment>(
    provider: &dyn AsyncRecipeProvider<E>,
    key: &Key,
    envref: EnvRef<E>,
) -> Result<bool, Error> {
    match provider.recipe_opt(key, envref).await? {
        Some(recipe) => Ok(!recipe.is_source_declaration()),
        None => Ok(false),
    }
}

/// The written status of a supplied value [`written_status`] leaves to the recipe: `Override`
/// when the key has a recipe (the value overrides what the recipe would produce), `Source`
/// otherwise.
fn written_status_with_recipe(has_recipe: bool) -> Status {
    if has_recipe {
        Status::Override
    } else {
        Status::Source
    }
}

/// A value written already `Expired`: log the expiry now, the moment Liquers learns of it, then
/// say that the diagnostics come after the fact. The structured `expiry_reason` is left as
/// supplied — for this route its cause is usually unknown to Liquers, and inventing one would
/// assert a cause nobody observed.
fn log_supplied_expiry_record(record: &mut MetadataRecord, key: &Key, route: &str) {
    record.add_log_entry(LogEntry::warning("Asset expired".to_string()));
    let detail = match &record.expiry_reason {
        Some(reason) => format!(
            "Expiry recorded after the fact: {key} was written already expired ({route}); \
             supplied reason: {}",
            reason.log_entry(&key.to_string()).message
        ),
        None => format!(
            "Expiry recorded after the fact: {key} was written already expired ({route}); \
             its original cause is unknown"
        ),
    };
    record.add_log_entry(LogEntry::info(detail));
}

/// [`log_supplied_expiry_record`] for a `Metadata`. Legacy metadata is left untouched, as
/// `record_expiry` leaves it.
fn log_supplied_expiry(metadata: &mut Metadata, key: &Key, route: &str) {
    match metadata {
        Metadata::MetadataRecord(record) => log_supplied_expiry_record(record, key, route),
        Metadata::LegacyMetadata(_) => {}
    }
}

/// Whether a live asset's status says nothing about the key yet, so the stored status decides
/// (see [`AssetManager::remove`]): an asset just created by a `get` is `None` or `Recipe`.
fn live_status_defers_to_store(status: Status) -> bool {
    match status {
        Status::None | Status::Recipe => true,
        Status::Directory
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial
        | Status::Error
        | Status::Storing
        | Status::Ready
        | Status::Expired
        | Status::Source
        | Status::Override
        | Status::Cancelled
        | Status::Volatile => false,
    }
}

/// What [`AssetManager::remove`] does with a key.
enum RemoveAction {
    /// Delete the value and the key's place in the dependency graph, cascading to dependents.
    Delete,
    /// Drop a recipe-computed value; keep the stored record as `Recipe` with its version.
    DropComputed,
    /// Nothing to remove (a recipe key with no value).
    Nothing,
}

/// The stored record kept by [`AssetManager::remove`] for a dropped computed value: status
/// `Recipe`, data-bearing fields cleared, version and dependencies kept. `None` for legacy
/// metadata, which cannot carry the version faithfully and is deleted instead.
fn dropped_computed_metadata<E: Environment>(metadata: Metadata) -> Option<Metadata> {
    match metadata {
        Metadata::MetadataRecord(mut record) => {
            record.status = Status::Recipe;
            record.file_size = None;
            record.is_error = false;
            record.error_data = None;
            record.progress.clear();
            record.add_log_entry(LogEntry::info(
                "Computed value removed; the recipe remains".to_string(),
            ));
            let mut metadata = Metadata::MetadataRecord(record);
            retype_as_none::<E>(&mut metadata);
            Some(metadata)
        }
        Metadata::LegacyMetadata(_) => None,
    }
}

/// Access to the runtime dependency graph owned by an [`AssetManager`].
///
/// Dependency tracking is automatic: the default methods of [`AssetManager`] drive the graph.
/// An implementation owns exactly one [`DependencyManager`](crate::dependencies::DependencyManager)
/// (create it with `DependencyManager::new()` or `Default`), stores it in the manager and returns
/// the same reference on every call. The graph type is opaque; it is not meant to be called
/// directly.
pub trait DependencyManagerAccess<E: Environment> {
    fn dependency_manager(&self) -> &crate::dependencies::DependencyManager<E>;
}

/// Access to the lock that serializes keyed mutations (`remove`, `set_binary`,
/// `set_state`, `to_override`, `expire`, `set_description`), so they can be written once as
/// default methods of [`AssetManager`].
///
/// Contract: one lock per manager, the same one on every call. It serialises keyed mutations and
/// must never be taken while an asset's `data` lock is held.
///
/// The lock is a non-reentrant `tokio::sync::Mutex`: a method holding it must not call another
/// method that takes it (`get`, `owned_key_asset`, `to_override`, `set_binary`, `set_state`,
/// `remove`, `remove_expired_from_maps`).
pub trait KeyMutationAccess {
    fn key_mutation_lock(&self) -> &tokio::sync::Mutex<()>;
}

/// What to do when a stored value's bytes no longer match its recorded version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalChangePolicy {
    /// Keep the new content as the user's: a recipe-backed value becomes `Override`.
    #[default]
    UserInput,
    /// Treat the content as damaged: delete the stored copy, so the recipe recomputes it.
    Corrupted,
}

impl ExternalChangePolicy {
    /// True for the default; used by `skip_serializing_if`.
    pub fn is_user_input(&self) -> bool {
        matches!(self, ExternalChangePolicy::UserInput)
    }
}

/// What [`AssetManager::apply_external_change`] does with a stored value whose bytes no longer
/// match its recorded version (Part G of `dependency-audit-and-expiry-provenance`).
///
/// Decided by [`external_change_action`]. The changed asset itself is never expired: it becomes
/// input, or is deleted. Its dependents are expired with
/// [`ExpiryCause::UpdatedInStore`](crate::metadata::ExpiryCause::UpdatedInStore).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChangeAction {
    /// `Source` / `Override` (or a value whose recipe is gone): keep the status, adopt `actual`
    /// as the version.
    AcceptAsInput { actual: Version },
    /// Recipe-backed, [`ExternalChangePolicy::UserInput`]: set status `Override`, adopt `actual`.
    ConvertToOverride { actual: Version },
    /// Recipe-backed, [`ExternalChangePolicy::Corrupted`]: remove data and metadata from the
    /// store, so the recipe recomputes the value.
    Delete,
}

/// The decision table for content changed outside Liquers (Phase 2, G2).
///
/// `status` is the stored status, except for a file with no metadata (recorded version 0 on a
/// stored `Source` or `None`), for which the caller passes `Source` when the key has no recipe
/// and `Ready` when it has one — [`external_change_status`] does that mapping. `None` means the
/// status is not checked: there is no reusable stored value to protect.
pub fn external_change_action(
    status: Status,
    has_recipe: bool,
    policy: ExternalChangePolicy,
    actual: Version,
) -> Option<ExternalChangeAction> {
    match status {
        // A `Source` is always input (even when a recipe was added since), and an `Override` is
        // the user's by definition: neither is ever converted or deleted.
        Status::Source | Status::Override => Some(ExternalChangeAction::AcceptAsInput { actual }),
        Status::Ready | Status::Expired => {
            if !has_recipe {
                // The recipe was removed since: there is nothing to recompute from.
                return Some(ExternalChangeAction::AcceptAsInput { actual });
            }
            match policy {
                ExternalChangePolicy::UserInput => {
                    Some(ExternalChangeAction::ConvertToOverride { actual })
                }
                ExternalChangePolicy::Corrupted => Some(ExternalChangeAction::Delete),
            }
        }
        Status::None
        | Status::Directory
        | Status::Recipe
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial
        | Status::Error
        | Status::Storing
        | Status::Cancelled
        | Status::Volatile => None,
    }
}

/// The status [`external_change_action`] is asked about for a stored entry.
///
/// **"No metadata", operationally.** A store cannot be relied on to say that a file had no
/// sidecar: `AsyncFileStore` synthesizes and writes one (status `Source`, no version) on a bare
/// file's first read (`STORE-NO-READ-ONLY-ADAPTER`), and a memory store always holds some metadata.
/// So a file with no metadata is recognised by a recorded version of 0 on a stored status of
/// `Source` or `None`, and is asked about as `Source` without a recipe and as `Ready` with one
/// (Phase 2, Revision 2 clarification 3). A value Liquers wrote always carries a version, so this
/// does not catch one.
pub fn external_change_status(stored_status: Status, recorded: Version, has_recipe: bool) -> Status {
    let no_metadata = recorded.is_unknown()
        && match stored_status {
            Status::Source | Status::None => true,
            Status::Directory
            | Status::Recipe
            | Status::Submitted
            | Status::Dependencies
            | Status::Processing
            | Status::Partial
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Cancelled
            | Status::Override
            | Status::Volatile => false,
        };
    if !no_metadata {
        stored_status
    } else if has_recipe {
        Status::Ready
    } else {
        Status::Source
    }
}

/// The status stored bytes are reused under: `stored`, except that a record with no status and
/// no recorded version — a file with no metadata — reads as [`external_change_status`] maps it.
///
/// Only `None` is mapped. A stored `Source` without a version keeps its status even when a recipe
/// exists, so what the fast track reports for it is unchanged. A `None` with a known version is
/// not the no-metadata case (Liquers never writes one) and is still refused.
pub fn reusable_stored_status(stored: Status, recorded: Version, has_recipe: bool) -> Status {
    match stored {
        Status::None => external_change_status(stored, recorded, has_recipe),
        Status::Directory
        | Status::Recipe
        | Status::Submitted
        | Status::Dependencies
        | Status::Processing
        | Status::Partial
        | Status::Error
        | Status::Storing
        | Status::Ready
        | Status::Expired
        | Status::Source
        | Status::Cancelled
        | Status::Override
        | Status::Volatile => stored,
    }
}

/// Applies [`reusable_stored_status`] to `metadata` read with its bytes from the store, in place.
///
/// A store may return data whose record carries no status: one written through `set` with a
/// caller's record that had none, or a page-implemented store answering with partial metadata.
/// When the status changes, a warning naming `key` and the new status goes into the record's log.
/// Nothing is written back — a read never writes, which keeps read-only mounts read-only. The
/// recipe provider is asked only for a stored `None`, so the common path costs nothing extra.
async fn adopt_stored_status<E, M>(
    manager: &M,
    key: &Key,
    metadata: &mut Metadata,
) -> Result<(), Error>
where
    E: Environment,
    M: AssetManager<E> + ?Sized,
{
    let inferred = metadata.is_inferred();
    if metadata.status() != Status::None && !inferred {
        return Ok(());
    }
    let has_recipe = recipe_recomputes(
        manager.get_recipe_provider().as_ref(),
        key,
        manager.try_get_envref()?,
    )
    .await?;
    if inferred {
        // An inferred record says nothing the data does not (`storage-none-computed-values`):
        // without a recipe it stands; under one, the store has no record of what made the bytes,
        // so they are a file with no metadata, and the version check decides by the
        // environment's `ExternalChangePolicy`.
        if !has_recipe {
            return Ok(());
        }
        metadata.set_status(Status::None)?;
        metadata.set_version(None)?;
        metadata.add_log_entry(LogEntry::info(format!(
            "the record of {key} was inferred, not stored; read as a file with no metadata"
        )))?;
    }
    let stored = metadata.status();
    let recorded = metadata.version().unwrap_or_else(Version::unknown);
    let status = reusable_stored_status(stored, recorded, has_recipe);
    if status != stored {
        metadata.set_status(status)?;
        metadata.add_log_entry(LogEntry::warning(format!(
            "no status was stored for {key}; read as {status:?}"
        )))?;
    }
    Ok(())
}

/// Whether a stored entry is checked at all. Whether the key has a recipe never changes the
/// answer, only the action, so it can be asked before the recipe (and the bytes) are read.
fn external_change_checked(stored_status: Status, recorded: Version) -> bool {
    let status = external_change_status(stored_status, recorded, false);
    external_change_action(
        status,
        false,
        ExternalChangePolicy::UserInput,
        Version::unknown(),
    )
    .is_some()
}

/// Whether applying `action` writes the sidecar. Everything is written except an
/// `AcceptAsInput` whose recorded version was 0: a file with no metadata and no recipe is adopted
/// in memory only (owner decision, 2026-10-02), because nothing about the value changes and the
/// next process computes the same hash, and writing would litter the store with sidecars on a
/// whole-store sweep. Under a recipe the status changes, so `ConvertToOverride` is written.
fn external_change_writes_sidecar(recorded: Version, action: &ExternalChangeAction) -> bool {
    match action {
        ExternalChangeAction::AcceptAsInput { .. } => !recorded.is_unknown(),
        ExternalChangeAction::ConvertToOverride { .. } => true,
        ExternalChangeAction::Delete => false,
    }
}

/// The warning logged on a changed asset (Phase 2, G2). `None` for `Delete`, whose metadata is
/// gone with the value; that is reported on stderr instead.
fn external_change_log_entry(
    key: &Key,
    recorded: Version,
    action: &ExternalChangeAction,
) -> Option<LogEntry> {
    match action {
        ExternalChangeAction::AcceptAsInput { .. }
        | ExternalChangeAction::ConvertToOverride { .. } => {}
        ExternalChangeAction::Delete => return None,
    }
    let message = match recorded.kind() {
        VersionKind::ContentHash => {
            format!("content of {key} changed outside Liquers; accepted as user input")
        }
        VersionKind::Timestamp | VersionKind::Unknown => format!(
            "no content hash was recorded for {key}; adopting its content as user input"
        ),
    };
    Some(LogEntry::warning(message))
}

/// Adopt an accepted change into `metadata`: the version becomes `actual`, a conversion sets
/// `Override`, and, when the sidecar is written, the warning is logged. `Delete` changes nothing.
fn adopt_external_change(
    metadata: &mut Metadata,
    key: &Key,
    recorded: Version,
    action: &ExternalChangeAction,
) {
    let (actual, status) = match action {
        ExternalChangeAction::AcceptAsInput { actual } => (*actual, None),
        ExternalChangeAction::ConvertToOverride { actual } => (*actual, Some(Status::Override)),
        ExternalChangeAction::Delete => return,
    };
    if let Err(e) = metadata.set_version(Some(actual)) {
        eprintln!("Could not record version {actual:?} on {key}: {e}");
    }
    if let Some(status) = status {
        if let Err(e) = metadata.set_status(status) {
            eprintln!("Could not set status {status:?} on {key}: {e}");
        }
    }
    if external_change_writes_sidecar(recorded, action) {
        if let Some(entry) = external_change_log_entry(key, recorded, action) {
            let _ = metadata.add_log_entry(entry);
        }
    }
}

/// The version-verification policy for `key`: the store's, when the mount configured one (a
/// `content_hash` handler, `specs/design/store-adapters/`), otherwise the manager's.
fn effective_version_verification<E, M>(manager: &M, key: &Key) -> VersionVerification
where
    E: Environment,
    M: AssetManager<E> + ?Sized,
{
    manager
        .get_envref()
        .get_async_store()
        .version_verification(key)
        .unwrap_or_else(|| manager.version_verification())
}

/// Re-hash `bytes` against the version recorded in `metadata` and decide what to do about a
/// mismatch. `Ok(None)`: verified, not checked, or verification is `Off`. Changes nothing.
async fn decide_external_change<E, M>(
    manager: &M,
    key: &Key,
    bytes: &[u8],
    metadata: &Metadata,
) -> Result<Option<(Version, ExternalChangeAction)>, Error>
where
    E: Environment,
    M: AssetManager<E> + ?Sized,
{
    match effective_version_verification(manager, key) {
        VersionVerification::Off => return Ok(None),
        VersionVerification::OnRead => {}
    }
    let recorded = metadata.version().unwrap_or_else(Version::unknown);
    if !external_change_checked(metadata.status(), recorded) {
        return Ok(None);
    }
    let actual = match recorded.verify(bytes) {
        VersionCheck::Verified => return Ok(None),
        VersionCheck::Mismatch { actual, .. } => actual,
    };
    let has_recipe = recipe_recomputes(
        manager.get_recipe_provider().as_ref(),
        key,
        manager.try_get_envref()?,
    )
    .await?;
    let status = external_change_status(metadata.status(), recorded, has_recipe);
    Ok(
        external_change_action(status, has_recipe, manager.external_change_policy(), actual)
            .map(|action| (actual, action)),
    )
}

/// The verification step of a store read that holds no asset lock (the store branches of
/// [`AssetManager::get_any_status`] / [`AssetManager::get_binary_any_status`]): decide, apply,
/// and adopt the result into the `metadata` about to be returned. `Ok(false)` when the stored
/// value was deleted (`Corrupted`), so there is nothing left to return.
async fn verify_store_read<E, M>(
    manager: &M,
    key: &Key,
    bytes: &[u8],
    metadata: &mut Metadata,
) -> Result<bool, Error>
where
    E: Environment,
    M: AssetManager<E> + ?Sized,
{
    let Some((actual, action)) = decide_external_change(manager, key, bytes, metadata).await?
    else {
        return Ok(true);
    };
    let recorded = metadata.version().unwrap_or_else(Version::unknown);
    if let Err(e) = manager
        .apply_external_change(key, metadata, actual, action.clone())
        .await
    {
        eprintln!("Could not apply the outside change of {key}: {e}");
    }
    match action {
        ExternalChangeAction::Delete => Ok(false),
        ExternalChangeAction::AcceptAsInput { .. }
        | ExternalChangeAction::ConvertToOverride { .. } => {
            adopt_external_change(metadata, key, recorded, &action);
            Ok(true)
        }
    }
}

/// An outside change found by `try_fast_track`, carried to [`AssetRef::fast_track`].
#[derive(Debug, Clone)]
pub(crate) struct PendingExternalChange {
    key: Key,
    /// The stored metadata the decision was made on.
    recorded: Metadata,
    actual: Version,
    action: ExternalChangeAction,
}

/// What [`AssetManager::verify_stored_versions`] found.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionVerificationReport {
    /// Stored bytes matching their recorded version.
    pub verified: Vec<Key>,
    /// Not checked: no bytes to check (the store holds metadata but no data object), or a status
    /// with no reusable stored value (`external_change_action` returns `None`).
    pub skipped: Vec<Key>,
    /// Changed outside Liquers, with the action taken — in `ReportOnly`, the action that *would*
    /// be taken.
    pub changed: Vec<(Key, ExternalChangeAction)>,
}

/// An ad-hoc asset that runs a closure, made by [`AssetManager::closure_asset`].
///
/// Code outside a command that needs a [`Context`] for its own Rust work (a top-level template
/// render, a binding's read of a context-bound value) runs it here: the closure gets the asset's
/// context, with its status, cancellation, log, dependency recording and nested evaluation, and
/// returns the asset's value plus a result of its own. `run` consumes the handle, so a closure
/// runs at most once. To cancel, clone [`Self::asset`] first and call [`AssetRef::cancel`].
///
/// ```ignore
/// let closure = envref.get_asset_manager().closure_asset("template render")?;
/// let asset = closure.asset().clone(); // to cancel it, or read it afterwards
/// let warnings = closure
///     .run(|context| async move { Ok((Value::from("12"), vec!["w"])) }, None)
///     .await?; // Some(vec!["w"]); None if it was cancelled before it ran
/// ```
pub struct ClosureAsset<E: Environment> {
    asset: AssetRef<E>,
}

impl<E: Environment> ClosureAsset<E> {
    /// The asset, to cancel, follow or read. Clone it before `run` to cancel a running closure.
    pub fn asset(&self) -> &AssetRef<E> {
        &self.asset
    }

    /// Runs `body` under the spawning harness (native).
    ///
    /// `Ok(Some(t))` when the body produced its value (the asset is then `Ready` with it);
    /// `Ok(None)` when it never ran, because the asset was cancelled before the run claimed it;
    /// `Err` when the body failed or panicked (the asset is `Error`) or was cancelled mid-run (the
    /// asset is `Cancelled`, and the body's future was dropped). Await it to the end: dropping it
    /// is not cancellation.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn run<T, F, Fut>(self, body: F, payload: Option<E::Payload>) -> Result<Option<T>, Error>
    where
        F: FnOnce(Context<E>) -> Fut,
        Fut: std::future::Future<Output = Result<(E::Value, T), Error>>,
    {
        // The asset holds the environment weakly and the context's reference ends with the body,
        // so a caller dropping its last `EnvRef` mid-run would fail the completion that follows.
        let _envref = self.asset.try_get_envref().await?;
        if !self.asset.claim_closure_run().await? {
            return Ok(None);
        }
        let mut out = None;
        self.asset
            .run_with_future(self.asset.compute_closure(body, payload, &mut out))
            .await?;
        Ok(out)
    }

    /// As [`Self::run`], under the single-task harness (wasm32, immediate-mode managers).
    ///
    /// If this future is dropped while the body runs, the asset ends `Cancelled` (never repaired
    /// to its placeholder recipe) and its waiters are released.
    pub async fn run_inline<T, F, Fut>(
        self,
        body: F,
        payload: Option<E::Payload>,
    ) -> Result<Option<T>, Error>
    where
        F: FnOnce(Context<E>) -> Fut,
        Fut: std::future::Future<Output = Result<(E::Value, T), Error>>,
    {
        // As in `run`: pinned until the run has completed, not only while the claim is held.
        let _envref = self.asset.try_get_envref().await?;
        let mut out = None;
        self.asset
            .run_with_future_inline(self.asset.compute_closure(body, payload, &mut out))
            .await?;
        Ok(out)
    }
}

/// Asset evaluation, keyed mutation, recovery, directory, and lifecycle service.
///
/// An [`Environment`] selects one implementation through its `AssetManager`
/// associated type. `DefaultAssetManager` provides queued native execution;
/// [`ImmediateAssetManager`] provides inline execution. Call [`Self::start`] after
/// the environment back-reference has been installed; environment initialization
/// normally performs that lifecycle step.
///
/// Methods such as [`Self::set_binary`], [`Self::set_state`], [`Self::remove`],
/// [`Self::get_any_status`], and [`Self::to_override`] operate only on
/// [keyed assets](crate::assets#keyed-assets-storing-and-persistence) — assets associated with a
/// key, which are the only ones a store can hold. Query evaluation is available through
/// [`Self::get_asset`].
///
/// The manager is also what *decides* keyedness: it constructs every asset and passes the key
/// (or `None`) to [`AssetData::new`]. See
/// [Where the key comes from](crate::assets#where-the-key-comes-from-and-how-to-read-it-back).
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
pub trait AssetManager<E: Environment>:
    crate::maybe_send::MaybeSend + crate::maybe_send::MaybeSync
    + DependencyManagerAccess<E>
    + KeyMutationAccess
{
    /// The configured audit policy. Default: `Explicit`.
    fn dependency_audit_policy(&self) -> DependencyAuditPolicy {
        DependencyAuditPolicy::Explicit
    }
    /// Whether stored bytes are re-hashed on read. Default: `OnRead`.
    fn version_verification(&self) -> VersionVerification {
        VersionVerification::OnRead
    }
    /// What a mismatch on a recipe-backed value means. Default: `UserInput`.
    fn external_change_policy(&self) -> ExternalChangePolicy {
        ExternalChangePolicy::UserInput
    }
    /// Caching strategy of a keyed asset whose recipe states none. Default: `All`.
    fn recipe_cache_strategy(&self) -> CacheStrategy {
        CacheStrategy::All
    }
    /// Caching strategy of a top-level non-keyed query. Default: `All`.
    fn query_cache_strategy(&self) -> CacheStrategy {
        CacheStrategy::All
    }
    /// Whether predecessor boundaries are cut. Default: `true`; `false` is a debugging aid.
    fn cut_predecessors(&self) -> bool {
        true
    }
    /// The stale-run policy's cancel time window: a running keyed asset that a recipe or input
    /// change supersedes is cancelled if its run started less than this ago, and detached
    /// otherwise. Default: [`crate::environment_builder::DEFAULT_STALE_RUN_CANCEL_WINDOW_MS`].
    fn stale_run_cancel_window(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            crate::environment_builder::DEFAULT_STALE_RUN_CANCEL_WINDOW_MS,
        )
    }
    /// Where this manager keeps detached runs. Default `None`: the manager never detaches, so
    /// every superseded run is cancelled, whatever its age.
    fn detached_runs(&self) -> Option<&DetachedRuns<E>> {
        None
    }

    /// Resolves a query to an asset.
    ///
    /// A pure key query delegates to [`Self::get`] and therefore yields a
    /// [keyed asset](crate::assets#keyed-assets-storing-and-persistence); any other query yields
    /// a non-keyed one, which is cached in the query map but never written to the store. The
    /// return-time guarantee depends on [`Self::eval_mode`]: queued managers may return a
    /// scheduled handle, while inline managers return after evaluation.
    async fn get_asset(&self, query: &Query) -> Result<AssetRef<E>, Error>;
    /// Applies a recipe to a supplied initial state, with an optional execution payload.
    ///
    /// The operation is ad hoc: the asset is inserted into no key or query cache, is never
    /// reused, and is not a [keyed asset](crate::assets#keyed-assets-storing-and-persistence), so
    /// it is never written to the store — [`AssetRef::key`] on the result is always `None`.
    /// A supplied state or
    /// a payload already makes the result unshareable, so there is nothing to gain by queueing it
    /// — evaluation therefore completes before this returns, on both managers, and consumes no
    /// job-queue slot. Taking a slot while the caller already holds one is the deadlock shape
    /// `ASSETS-FIX1` #17 describes.
    async fn apply(
        &self,
        recipe: Recipe,
        to: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error>;
    /// As [`Self::apply`], but returns the ad-hoc asset without waiting for its evaluation, so
    /// that its progress can be followed (`specs/design/axum-query-named-arguments/`).
    ///
    /// A queued manager queues the asset and returns at once. An inline manager evaluates it and
    /// returns it even when the evaluation failed — the failure is recorded in the asset — where
    /// `apply` would return the error. There is no payload: the job queue runs `run(None)`.
    ///
    /// Unlike `apply` this takes a job-queue slot, so it must not be called from inside an
    /// evaluation (the deadlock shape of `ASSETS-FIX1` #17); it is for top-level callers such
    /// as a web request. The default builds the asset itself and evaluates it inline before
    /// returning it — failed or not — which is correct for an inline manager; a queued manager
    /// overrides it to queue instead (as `DefaultAssetManager` does).
    async fn apply_queued(&self, recipe: Recipe, to: State<E::Value>) -> Result<AssetRef<E>, Error> {
        let asset_ref =
            AssetData::new_ext(self.next_id_for_asset(), recipe, to, None, self.try_get_envref()?)
                .to_ref();
        // An error is already recorded in the asset's status and metadata.
        let _ = asset_ref.run_inline(None).await;
        Ok(asset_ref)
    }
    /// A new [closure asset](ClosureAsset): an ad-hoc asset that runs a Rust closure through the
    /// same harness as a recipe, so the closure gets the asset's [`Context`].
    ///
    /// Like [`Self::apply`], the asset is in no key or query map, never reused, not keyed and
    /// never stored, and it takes no job-queue slot. It starts `Submitted`, with a placeholder
    /// recipe titled `title`, so cancelling it before [`ClosureAsset::run`] ends it `Cancelled`
    /// without running the closure. Fails only when the environment is gone.
    fn closure_asset(&self, title: &str) -> Result<ClosureAsset<E>, Error> {
        let recipe = Recipe {
            title: title.to_string(),
            ..Recipe::default()
        };
        let mut data = AssetData::new_ext(
            self.next_id_for_asset(),
            recipe,
            State::new(),
            None,
            self.try_get_envref()?,
        );
        data.runs_closure = true;
        data.set_status(Status::Submitted)?;
        Ok(ClosureAsset {
            asset: data.to_ref(),
        })
    }
    /// Applies a recipe to a supplied state and evaluates it before returning.
    ///
    /// Superseded by [`Self::apply`], which now carries the payload and always evaluates before
    /// returning. Kept as a forwarding default so an out-of-tree implementor gets a deprecation
    /// warning rather than a compile error.
    #[deprecated(
        note = "use `apply(recipe, to, payload)`; every apply now evaluates before returning"
    )]
    async fn apply_immediately(
        &self,
        recipe: Recipe,
        to: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        self.apply(recipe, to, payload).await
    }
    /// Resolves a [keyed asset](crate::assets#keyed-assets-storing-and-persistence) — the
    /// returned asset records `key`, so it is one of the two ways (with a pure key query through
    /// [`Self::get_asset`]) to obtain an asset that can be stored and loaded back.
    ///
    /// Managers may reuse a non-volatile cached entry or fast-track a stored value.
    /// Cached `Expired`, `Error`, and `Cancelled` entries are treated as misses.
    /// Return timing depends on [`Self::eval_mode`].
    async fn get(&self, key: &Key) -> Result<AssetRef<E>, Error>;
    /// Returns the recipe for a key, if one exists.
    ///
    /// A recipe that requires an evaluation payload is rejected here: keys are a payload
    /// boundary. This is the earliest funnel where a recipe is resolved *for a key*, so the
    /// rejection precedes asset creation and volatility resolution. Implementations should not
    /// override it without keeping that check.
    ///
    /// A caller that only needs to know whether a recipe *exists* — to decide that a written value
    /// is an `Override`, or what removing or expiring a key does — asks the provider's
    /// [`AsyncRecipeProvider::can_make`] instead: overriding and deleting are independent of the
    /// payload boundary, so they must not fail on a recipe evaluation would refuse.
    async fn recipe_opt(&self, key: &Key) -> Result<Option<Recipe>, Error> {
        let recipe = self
            .get_recipe_provider()
            .recipe_opt(key, self.try_get_envref()?)
            .await?;
        if let Some(recipe) = &recipe {
            let envref = self.try_get_envref()?;
            recipe.to_plan_for_key(envref.get_command_metadata_registry(), key)?;
        }
        Ok(recipe)
    }
    /// Returns whether the keyed resource's recipe is volatile.
    async fn is_volatile(&self, key: &Key) -> Result<bool, Error> {
        if let Some(recipe) = self.recipe_opt(key).await? {
            Ok(recipe.is_volatile(self.try_get_envref()?).await?)
        } else {
            Ok(false)
        }
    }

    /// Returns whether evaluating `query` is volatile, **without evaluating it**.
    ///
    /// The query counterpart of [`Self::is_volatile`]. A manager asks it before registering a
    /// query asset: a volatile asset must never be put in the manager's maps (it can be neither
    /// shared nor reused), so it is created fresh for each request instead.
    async fn is_volatile_query(&self, query: &Query) -> Result<bool, Error> {
        crate::interpreter::IsVolatile::is_volatile(query, self.try_get_envref()?).await
    }

    /// Resolve the asset for `query` and schedule it as a dependency of `parent`: start it
    /// immediately if queue capacity allows, otherwise enqueue it on `parent`'s local
    /// dependency queue (local-only parking — NOT parked in the global jobs list here).
    /// Does NOT record dependency facts or cycle-check — `Context` does that.
    ///
    /// `Context` calls this at most once per dependency per evaluation session and pins the
    /// result, so the stale-terminal refresh done here happens only on a session's first request.
    /// An implementation should:
    /// - return the asset even when evaluating it failed (the failure is recorded in the asset,
    ///   and the session pins it); return `Err` only when no asset could be produced;
    /// - not evaluate the dependency's own chain inside the caller's stack (the built-in managers
    ///   spawn a task per locally queued run, or prime a cold chain bottom-up).
    ///
    /// The built-in managers also give the asset `parent`'s evaluation session before it can
    /// start (the crate-private `AssetRef::adopt_evaluation_session`), so its own dependencies
    /// resolve in that session. An external manager cannot; its dependencies' upstream then
    /// resolves in sessions of their own (`EXTERNAL-MANAGER-CANNOT-SHARE-AN-EVALUATION-SESSION`).
    ///
    /// Default: plain `get_asset` (global submit) — a safe fallback for managers without a
    /// JobQueue; `DefaultAssetManager` overrides.
    async fn get_dependency_asset(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
    ) -> Result<AssetRef<E>, Error> {
        let _ = parent;
        self.get_asset(query).await
    }

    /// Evaluate an ad-hoc asset for a command of `parent` (`Context::apply`), inside `parent`'s
    /// evaluation session, so the dependencies it resolves are the ones `parent`'s evaluation
    /// uses.
    ///
    /// The built-in managers return the asset even when its evaluation failed: the failure is
    /// recorded in it, with the dependencies it read, which `Context::apply_ad_hoc` passes on.
    ///
    /// Default: [`Self::apply`], which evaluates it in a session of its own.
    async fn apply_for(
        &self,
        parent: &AssetRef<E>,
        recipe: Recipe,
        to: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        let _ = parent;
        self.apply(recipe, to, payload).await
    }

    /// Resolve the asset for `query` as a dependency of `parent`, forwarding `payload` to
    /// the evaluation.
    ///
    /// Called instead of [`Self::get_dependency_asset`] when the dependency's plan requires
    /// a payload. Such an asset is evaluated inline rather than through a job queue: it is
    /// volatile by construction, so it is fresh, unshared, and never persisted or reused,
    /// and there is nothing to gain by queueing it.
    ///
    /// Default: ignore the payload and delegate, preserving existing behavior for managers
    /// that have not opted in. Implementors that support payload evaluation override this.
    async fn get_dependency_asset_with_payload(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
        payload: Option<E::Payload>,
        payload_path: Vec<Query>,
    ) -> Result<AssetRef<E>, Error> {
        let _ = (payload, payload_path);
        self.get_dependency_asset(parent, query).await
    }

    /// Drain `parent`'s local dependency queue: claim and inline-run each still-runnable
    /// entry sequentially inside the caller's future. Default: no-op (managers without
    /// local queues have nothing to drain).
    async fn drain_dependencies(&self, parent: &AssetRef<E>) -> Result<(), Error> {
        let _ = parent;
        Ok(())
    }

    /// Claim-aware wait for `dependency` on behalf of `parent`: guarantees progress and
    /// maintains `Status::Dependencies` on the parent while waiting. Default: enter
    /// dependencies, await the dependency's own `get()`, then resume (correct, but without
    /// the local-queue progress guarantee — fine for managers whose `get_asset` submits
    /// globally).
    async fn wait_for_dependency(
        &self,
        parent: &AssetRef<E>,
        dependency: &AssetRef<E>,
    ) -> Result<State<E::Value>, Error> {
        parent.enter_dependencies(dependency).await?;
        let result = match dependency.get().await {
            // Cascade a cancelled dependency (see `DefaultAssetManager::wait_for_dependency`).
            Ok(state) if state.status() == Status::Cancelled => {
                Err(parent.cancelled_dependency_cause(dependency).await)
            }
            // A failed dependency is the dependent's error, as on `DefaultAssetManager`: `get`
            // hands back the failure as a no-value state, which a dependent must not receive as a
            // value. The dependency's own error is carried up unchanged.
            Ok(state) if state.status() == Status::Error => Err(match dependency.stored_error().await {
                Some(cause) => cause,
                None => Error::general_error(format!(
                    "Dependency {} did not produce a value (status {:?})",
                    dependency.expiry_subject().await,
                    Status::Error
                )),
            }),
            Ok(state) => Ok(state),
            Err(error) => {
                // The stale-dependency policy (see `DefaultAssetManager::wait_for_dependency`):
                // a dependency that expired during this evaluation is used as it stands and the
                // parent is marked for recomputation, rather than failing on `get`'s refusal to
                // hand out expired data. An expired dependency whose value is gone stays an error.
                if dependency.status().await == Status::Expired {
                    match dependency.poll_state_any_status().await {
                        Some(state) => {
                            parent.note_expired_dependency(dependency).await?;
                            Ok(state)
                        }
                        None => Err(error),
                    }
                } else {
                    Err(error)
                }
            }
        };
        parent.leave_dependencies_and_resume().await?;
        result
    }

    /// Status-aware removal of a keyed asset. Never triggers an evaluation.
    ///
    /// The status is the live asset's, unless it is `None`/`Recipe` (just created, nothing
    /// produced yet) or there is no live asset; then the stored status decides.
    ///
    /// | Status | Recipe? | Effect |
    /// |---|---|---|
    /// | `Directory` | any | `StatusConflict` — use [`Self::removedir`] |
    /// | any other | no | delete: the live asset, the dependency-graph entry and the stored entry; dependents are expired |
    /// | `Source`, `Override` | yes | delete the user value as above; the key falls back to its recipe |
    /// | stored with no status and no version (a file with no metadata) | yes | as `Override` |
    /// | stored with an inferred record (`storage-none-computed-values`) | yes | drop the value: the live asset is unmapped and the stored entry is deleted, since the mount keeps no record to rewrite; dependents are **not** expired |
    /// | computed (`Ready`, `Expired`, `Error`, in-flight, …) | yes | drop the value: the live asset is unmapped and the stored entry is rewritten as `Recipe` with its version kept; dependents are **not** expired |
    /// | none, or stored `Recipe` | yes | nothing to do |
    /// | nothing live, nothing stored | no | `AssetNotFound` |
    ///
    /// A live asset is cancelled, then receives [`AssetNotificationMessage::Removed`], then is
    /// unmapped. Dependents are expired before the key leaves the dependency graph, because the
    /// cascade walks the edges the removal deletes.
    async fn remove(&self, key: &Key) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock().lock().await;
        cancel_detached_run(self, key).await;
        let store = self.try_get_envref()?.get_async_store();
        let live = self.lookup_key_asset(key);
        let live_status = match &live {
            Some(asset) => Some(asset.status().await),
            None => None,
        };
        let is_dir = live_status == Some(Status::Directory) || store.is_dir(key).await?;
        if is_dir {
            return Err(Error::status_conflict(key, Status::Directory, "remove"));
        }
        let mut stored_metadata = if store.contains(key).await? {
            Some(store.get_metadata(key).await?)
        } else {
            None
        };
        let has_recipe = self
            .get_recipe_provider()
            .can_make(key, self.try_get_envref()?)
            .await?;

        let decisive = match live_status {
            Some(status) if !live_status_defers_to_store(status) => Some(status),
            // A stored record with no status and no version is a file with no metadata: under a
            // recipe a read serves its bytes and keeps them as user input (`Override`), so its
            // removal deletes them, as for any user value. A metadata-only entry with no status
            // is deleted too, which loses nothing: it holds no value.
            Some(_) | None => stored_metadata.as_ref().map(|m| {
                let recorded = m.version().unwrap_or_else(Version::unknown);
                match m.status() {
                    // An inferred record under a recipe keeps no trace of being user input, so
                    // the value drops back to its recipe (`storage-none-computed-values` AC-8).
                    _ if m.is_inferred() && has_recipe => Status::Ready,
                    Status::None if recorded.is_unknown() => Status::Override,
                    status => status,
                }
            }),
        };
        let action = if !has_recipe {
            if live.is_none() && stored_metadata.is_none() {
                return Err(Error::asset_not_found(key));
            }
            RemoveAction::Delete
        } else {
            match decisive {
                None => RemoveAction::Nothing,
                Some(status) => match status {
                    Status::None | Status::Recipe => RemoveAction::Nothing,
                    Status::Source | Status::Override => RemoveAction::Delete,
                    Status::Ready
                    | Status::Expired
                    | Status::Error
                    | Status::Cancelled
                    | Status::Volatile
                    | Status::Partial
                    | Status::Submitted
                    | Status::Dependencies
                    | Status::Processing
                    | Status::Storing => RemoveAction::DropComputed,
                    Status::Directory => {
                        return Err(Error::status_conflict(key, Status::Directory, "remove"))
                    }
                },
            }
        };

        // Nothing to remove from the store — but a live placeholder (a `None`/`Recipe` asset a
        // concurrent `get` has mapped and not yet submitted) is still unmapped below, so it cannot
        // be submitted after this removal reports success.
        if let (RemoveAction::Nothing, None) = (&action, &live) {
            return Ok(());
        }
        if let Some(asset) = &live {
            asset.cancel_for_replacement().await?;
            self.untrack_expiration(asset.id());
            self.remove_key_asset(key).await;
            // The cancel waited for a value write already in progress, which may have stored
            // the entry read above; act on the store as the write left it.
            stored_metadata = if store.contains(key).await? {
                Some(store.get_metadata(key).await?)
            } else {
                None
            };
        }
        let result = match action {
            RemoveAction::Nothing => Ok(()),
            RemoveAction::Delete => {
                let dep_key = crate::metadata::DependencyKey::from(key);
                self.cascade_expire_dependents(&dep_key, ExpiryCause::Removed)
                    .await;
                self.dependency_manager().remove(&dep_key).await;
                if stored_metadata.is_some() {
                    store.remove(key).await
                } else {
                    Ok(())
                }
            }
            RemoveAction::DropComputed => match stored_metadata {
                // Nothing to rewrite: the store keeps no record here, so only the data goes.
                Some(metadata) if metadata.is_inferred() => store.remove(key).await,
                Some(metadata) => match dropped_computed_metadata::<E>(metadata) {
                    Some(metadata) => store.set(key, &[], &metadata).await,
                    None => store.remove(key).await,
                },
                None => Ok(()),
            },
        };
        // The unmapped asset's last message, sent once the key shows its new state, so an
        // observer re-reading the key sees what the removal left.
        if let Some(asset) = &live {
            asset.notify_removed().await;
        }
        if result.is_ok() {
            // Holds `key_mutation_lock`; safe, because the refresh does not take it.
            self.refresh_listing_version(&key.parent()).await;
        }
        result
    }

    /// Expire a keyed asset and cascade to its dependents, whether it is live or only stored.
    ///
    /// `Ready` and `Override` become `Expired`; `Expired` is left as it is. Any other status,
    /// including `Source` (no recipe to recover from) and a recipe key with no value, is a
    /// `StatusConflict`. A key that is neither live, stored nor a recipe is `AssetNotFound`.
    async fn expire(&self, key: &Key) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock().lock().await;
        if let Some(asset) = self.lookup_key_asset(key) {
            let status = asset.status().await;
            if !live_status_defers_to_store(status) {
                return match status {
                    Status::Ready | Status::Override | Status::Expired => asset.expire().await,
                    Status::None
                    | Status::Recipe
                    | Status::Directory
                    | Status::Submitted
                    | Status::Dependencies
                    | Status::Processing
                    | Status::Partial
                    | Status::Error
                    | Status::Storing
                    | Status::Source
                    | Status::Cancelled
                    | Status::Volatile => Err(Error::status_conflict(key, status, "expire")),
                };
            }
        }
        let store = self.try_get_envref()?.get_async_store();
        if store.is_dir(key).await? {
            return Err(Error::status_conflict(key, Status::Directory, "expire"));
        }
        if store.contains(key).await? {
            let mut metadata = store.get_metadata(key).await?;
            let status = metadata.status();
            return match status {
                Status::Ready | Status::Override => {
                    // Unlike the cascade's best-effort `expire_stored_copy`, an explicit expire
                    // must not report success, or expire dependents, if the write failed.
                    // `set_status` first: it clears a reason on any other status, and the reason
                    // is recorded on the record that is about to be written.
                    metadata.set_status(Status::Expired)?;
                    self.record_expiry(
                        &mut metadata,
                        &key.to_string(),
                        &ExpiryReason::Direct {
                            cause: ExpiryCause::Explicit,
                        },
                    );
                    store.set_metadata(key, &metadata).await?;
                    let dep_key = crate::metadata::DependencyKey::from(key);
                    self.cascade_expire_dependents(&dep_key, ExpiryCause::Explicit)
                        .await;
                    Ok(())
                }
                Status::Expired => Ok(()),
                Status::None
                | Status::Recipe
                | Status::Directory
                | Status::Submitted
                | Status::Dependencies
                | Status::Processing
                | Status::Partial
                | Status::Error
                | Status::Storing
                | Status::Source
                | Status::Cancelled
                | Status::Volatile => Err(Error::status_conflict(key, status, "expire")),
            };
        }
        if self
            .get_recipe_provider()
            .can_make(key, self.try_get_envref()?)
            .await?
        {
            Err(Error::status_conflict(key, Status::Recipe, "expire"))
        } else {
            Err(Error::asset_not_found(key))
        }
    }

    /// Set the `title` and/or `description` of a `Source` asset; `None` leaves a field as it is.
    ///
    /// Only a user-supplied value (`Source`) can be described: the metadata of a computed value
    /// is owned by the asset manager, so any other status is a `StatusConflict`. Data and version
    /// are unchanged, so nothing is expired. Both arguments `None` is a `ParameterError`; a key
    /// that is neither live nor stored is `KeyNotFound`.
    async fn set_description(
        &self,
        key: &Key,
        title: Option<String>,
        description: Option<String>,
    ) -> Result<(), Error> {
        if title.is_none() && description.is_none() {
            return Err(Error::from_error(
                ErrorType::ParameterError,
                format!("Nothing to set for '{}': give a title, a description or both", key),
            ));
        }
        let _mutation = self.key_mutation_lock().lock().await;
        let store = self.try_get_envref()?.get_async_store();
        let stored = store.contains(key).await?;
        if let Some(asset) = self.lookup_key_asset(key) {
            let status = asset.status().await;
            if !live_status_defers_to_store(status) {
                if status != Status::Source {
                    return Err(Error::status_conflict(key, status, "describe"));
                }
                asset
                    .set_description_fields(title.clone(), description.clone())
                    .await?;
                if stored {
                    let mut metadata = store.get_metadata(key).await?;
                    set_metadata_description(&mut metadata, title, description)?;
                    store.set_metadata(key, &metadata).await?;
                }
                return Ok(());
            }
        }
        if !stored {
            return Err(Error::key_not_found(key));
        }
        let mut metadata = store.get_metadata(key).await?;
        let status = metadata.status();
        if status != Status::Source {
            return Err(Error::status_conflict(key, status, "describe"));
        }
        set_metadata_description(&mut metadata, title, description)?;
        store.set_metadata(key, &metadata).await
    }

    /// Remove a directory and everything in it.
    ///
    /// Every key under it ([`Self::listdir_keys_deep`]) is removed with [`Self::remove`], deepest
    /// first, so user values cascade to their dependents and computed values do not; then
    /// `store.removedir` deletes what is left, including the directory's recipes and the `Recipe`
    /// entries `remove` kept. Takes no lock itself: each `remove` takes and releases it.
    ///
    /// Not atomic: on failure the keys already removed stay removed, and the error names the key
    /// that failed. An absent key is `KeyNotFound`; a key that is not a directory is a
    /// `StatusConflict`.
    async fn removedir(&self, key: &Key) -> Result<(), Error> {
        let store = self.try_get_envref()?.get_async_store();
        if !store.is_dir(key).await? {
            if !store.contains(key).await? {
                return Err(Error::key_not_found(key));
            }
            let status = store.get_metadata(key).await?.status();
            return Err(Error::status_conflict(key, status, "removedir"));
        }
        let mut keys = self.listdir_keys_deep(key).await?;
        keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let mut directories = vec![key.clone()];
        for subkey in keys {
            if store.is_dir(&subkey).await? {
                directories.push(subkey);
                continue;
            }
            match self.remove(&subkey).await {
                Ok(()) => {}
                Err(e) if e.error_type.is(ErrorCategory::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        store.removedir(key).await?;
        // The parent's membership changed; refreshed before the lock is taken (see
        // `refresh_listing_version`).
        self.refresh_listing_version(&key.parent()).await;
        // Directory assets made live by `get`/`makedir` describe what no longer exists.
        let _mutation = self.key_mutation_lock().lock().await;
        for directory in directories {
            if let Some(asset) = self.lookup_key_asset(&directory) {
                asset.notify_removed().await;
                self.untrack_expiration(asset.id());
                self.remove_key_asset(&directory).await;
            }
        }
        Ok(())
    }

    /// Remove asset for a query (resolves to key first)
    async fn remove_asset(&self, query: &Query) -> Result<(), Error> {
        if let Some(key) = query.key() {
            self.remove(&key).await
        } else {
            Err(Error::general_error(format!(
                "Cannot remove asset for non-key query: {}",
                query
            )))
        }
    }

    /// Set binary data and metadata for a key asset.
    /// - Sets binary representation and clears any existing deserialized data
    /// - Store only: Does NOT create AssetRef in memory; writes directly to store
    /// - Status is determined by recipe existence (Source/Override) unless input status is Expired or Error
    async fn set_binary(
        &self,
        key: &Key,
        binary: &[u8],
        metadata: MetadataRecord,
    ) -> Result<(), Error>;

    /// Set State (data + metadata) for a key asset.
    /// - Sets deserialized data and metadata from State
    /// - Memory + Store: Creates new AssetRef with State AND serializes to store
    /// - Supports non-serializable data (store metadata only if serialization fails)
    async fn set_state(&self, key: &Key, state: State<E::Value>) -> Result<(), Error>;

    /// Describe a keyed asset **without evaluating it**: the live asset's current state if there
    /// is one (including a cached `Expired`, `Error` or `Cancelled` entry, which `get` would
    /// re-evaluate), otherwise the stored entry, otherwise the recipe. `AssetNotFound` if none.
    async fn get_asset_info(&self, key: &Key) -> Result<AssetInfo, Error> {
        if let Some(assetref) = self.lookup_key_asset(key) {
            assetref.get_asset_info().await
        } else {
            let store = self.try_get_envref()?.get_async_store();
            if store.contains(key).await? {
                store.get_asset_info(key).await
            } else {
                let rp = self.get_recipe_provider();
                if rp.can_make(key, self.try_get_envref()?).await? {
                    rp.get_asset_info(key, self.try_get_envref()?).await
                } else {
                    Err(Error::asset_not_found(key))
                }
            }
        }
    }

    /// Whether `key` is stored, or listed by the recipe provider (shown in its directory).
    /// See [`Self::can_make`] for keys that can be produced without being listed.
    async fn contains(&self, key: &Key) -> Result<bool, Error> {
        let store = self.try_get_envref()?.get_async_store();
        if store.contains(key).await? {
            return Ok(true);
        }
        self.get_recipe_provider()
            .contains(key, self.try_get_envref()?)
            .await
    }

    /// Whether `key` can be got: stored, or producible by the recipe provider (listed or not).
    async fn can_make(&self, key: &Key) -> Result<bool, Error> {
        let store = self.try_get_envref()?.get_async_store();
        if store.contains(key).await? {
            return Ok(true);
        }
        self.get_recipe_provider()
            .can_make(key, self.try_get_envref()?)
            .await
    }

    /// List or iterator of all keys
    async fn keys(&self) -> Result<Vec<Key>, Error> {
        self.listdir_keys_deep(&Key::new()).await
    }

    /// Return names inside a directory specified by key.
    /// To get a key, names need to be joined with the key (key/name).
    /// Complete keys can be obtained with the listdir_keys method.
    async fn listdir(&self, key: &Key) -> Result<Vec<String>, Error> {
        let store = self.try_get_envref()?.get_async_store();
        let mut names = self
            .get_recipe_provider()
            .assets_with_recipes(key, self.try_get_envref()?)
            .await?
            .into_iter()
            .map(|resourcename| resourcename.name)
            .collect::<BTreeSet<String>>();
        store.listdir(key).await?.into_iter().for_each(|name| {
            names.insert(name);
        });
        Ok(names.into_iter().collect())
    }

    /// Return keys inside a directory specified by key.
    /// Only keys present directly in the directory are returned,
    /// subdirectories are not traversed.
    async fn listdir_keys(&self, key: &Key) -> Result<Vec<Key>, Error> {
        Ok(self
            .listdir(key)
            .await?
            .into_iter()
            .map(|name| key.join(name))
            .collect::<Vec<Key>>())
    }

    /// Return asset info of assets inside a directory specified by key.
    /// Only info of assets present directly in the directory are returned,
    /// subdirectories are not traversed.
    async fn listdir_asset_info(&self, key: &Key) -> Result<Vec<AssetInfo>, Error> {
        let names = self.listdir(key).await?;
        self.asset_info_of_names(key, &names).await
    }

    /// Asset info for the entries `names` of directory `key`, sorted as
    /// [`Self::listdir_asset_info`] sorts them.
    ///
    /// For a caller that already holds a listing ([`Self::listdir`]) and needs the value to
    /// describe exactly that snapshot, such as the directory step, which versions the same names.
    async fn asset_info_of_names(&self, key: &Key, names: &[String]) -> Result<Vec<AssetInfo>, Error> {
        let mut asset_info = Vec::new();
        for k in names.iter().map(|name| key.join(name)) {
            let info = self.get_asset_info(&k).await?;
            asset_info.push(info);
        }
        asset_info.sort_by(|a, b| {
            if a.is_dir {
                if b.is_dir {
                    a.filename.cmp(&b.filename)
                } else {
                    std::cmp::Ordering::Less
                }
            } else if b.is_dir {
                std::cmp::Ordering::Greater
            } else {
                a.filename.cmp(&b.filename)
            }
        });
        Ok(asset_info)
    }

    /// Every key under `key`: for each store directory `d` in the subtree, everything
    /// [`Self::listdir_keys`] reports for `d`, recipe-declared keys included. Never `key` itself.
    /// Only store directories are descended; the result is sorted and duplicate-free.
    async fn listdir_keys_deep(&self, key: &Key) -> Result<Vec<Key>, Error> {
        let store = self.try_get_envref()?.get_async_store();
        let mut keys = BTreeSet::new();
        let mut pending = vec![key.clone()];
        while let Some(dir) = pending.pop() {
            for name in self.listdir(&dir).await? {
                let child = dir.join(&name);
                if store.is_dir(&child).await? {
                    pending.push(child.clone());
                }
                keys.insert(child);
            }
        }
        Ok(keys.into_iter().collect())
    }

    /// Make a directory, and return an asset describing it (status `Directory`).
    ///
    /// The asset is not registered in the manager and nothing is evaluated. `get` on the key gives
    /// the same state, re-read from the store on every request (a directory is never cached).
    async fn makedir(&self, key: &Key) -> Result<AssetRef<E>, Error> {
        let store = self.try_get_envref()?.get_async_store();
        store.makedir(key).await?;
        // A new directory is a new member of its parent's listing.
        self.refresh_listing_version(&key.parent()).await;
        let mut data = AssetData::new(
            self.next_id_for_asset(),
            key.into(),
            Some(key.clone()),
            self.try_get_envref()?,
        );
        data.become_directory();
        Ok(data.to_ref())
    }

    // --- lifecycle / manager-primitive methods (moved from the concrete manager) ---

    /// This manager's evaluation mode (constant per implementation).
    fn eval_mode(&self) -> EvalMode;

    /// Look up a cached asset by key in this manager's key→asset map (sync, brief).
    fn lookup_key_asset(&self, key: &Key) -> Option<AssetRef<E>>;

    /// The live asset for `query`, **without creating or submitting one**.
    ///
    /// A pure-key query delegates to [`Self::lookup_key_asset`]; any other query is looked up in
    /// the manager's query map. `None` means nobody has requested the query, or its asset has been
    /// evicted (expired, volatile, or never cached). This is the observe-only counterpart of
    /// [`Self::get_asset`], which requests.
    fn lookup_query_asset(&self, query: &Query) -> Option<AssetRef<E>>;

    /// Remove a cached asset by key from this manager's key→asset map.
    async fn remove_key_asset(&self, key: &Key);

    /// Remove this key's entry only if it is still the asset with `asset_id`, reporting
    /// whether an entry was removed.
    ///
    /// The id check is what keeps a slow caller from evicting a replacement registered after
    /// its own lookup. The default below is lookup-compare-remove, which is correct but not
    /// atomic; both in-tree managers override it to do the whole thing under their map lock.
    async fn remove_key_asset_if(&self, key: &Key, asset_id: u64) -> bool {
        match self.lookup_key_asset(key) {
            Some(existing) if existing.id() == asset_id => {
                self.remove_key_asset(key).await;
                true
            }
            Some(_) | None => false,
        }
    }

    /// The asset currently registered as this key's owner, if any.
    ///
    /// **Non-evaluating.** This reads the key→asset map and never starts, submits, fast-tracks
    /// or resolves an evaluation, which is what makes it usable from *inside* an evaluation —
    /// the recipe-resolution step asks it whether it owns the key it is evaluating. Asking
    /// [`AssetManager::get`] instead recurses forever under an inline manager, which is the
    /// defect this method exists to remove.
    ///
    /// A volatile asset is never an owner: it cannot be shared and cannot be reused, so a
    /// volatile entry is dropped and `None` is returned. `None` therefore means "no asset is
    /// registered for this key", and the caller owns the key's recipe itself.
    async fn owned_key_asset(&self, key: &Key) -> Option<AssetRef<E>> {
        let asset = self.lookup_key_asset(key)?;
        if asset.is_volatile().await {
            self.remove_key_asset_if(key, asset.id()).await;
            return None;
        }
        Some(asset)
    }

    /// Next monotonic asset id.
    fn next_id_for_asset(&self) -> u64;

    /// The environment reference, supplied to the manager's constructor.
    ///
    /// The built-in managers hold it weakly, so this panics once the environment was dropped;
    /// use [`Self::try_get_envref`] where the manager may outlive it.
    fn get_envref(&self) -> EnvRef<E>;

    /// The environment reference, or an error once the environment was dropped.
    ///
    /// The default suits a manager that owns its environment strongly; the built-in managers,
    /// which hold it weakly, override it.
    fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        Ok(self.get_envref())
    }

    /// Cancel any pending expiration tracking for the given asset id. Immediate managers no-op.
    fn untrack_expiration(&self, asset_id: u64) {
        let _ = asset_id;
    }

    /// Verify the recorded dependency versions reachable from `query`, expiring what no longer
    /// holds.
    ///
    /// Under the default [`DependencyAuditPolicy::Explicit`](crate::environment_builder::DependencyAuditPolicy)
    /// nothing in `liquers-core` calls this: an audit runs only when the application asks for one
    /// (at startup, on a user action). [`DependencyAuditPolicy::OnLoad`](crate::environment_builder::DependencyAuditPolicy)
    /// instead checks each dependency on the fast track, without a whole-graph audit.
    ///
    /// Three outcomes per gap, from [`Self::dependency_version`]: a version that matches leaves the dependent
    /// alone, one that differs expires it, and no durable version at all expires it — an asset
    /// that left no trace cannot be shown to reconstruct identically.
    ///
    /// A non-keyed query has no recorded dependencies to audit and yields an empty report rather
    /// than an error.
    async fn trigger_dependency_audit(&self, query: &Query) -> Result<AuditReport, Error> {
        self.trigger_dependency_audit_with(query, AuditMode::Expire).await
    }

    /// [`Self::trigger_dependency_audit`] with an explicit [`AuditMode`].
    async fn trigger_dependency_audit_with(
        &self,
        query: &Query,
        mode: AuditMode,
    ) -> Result<AuditReport, Error> {
        let Some(key) = query.key() else {
            return Ok(AuditReport::default());
        };
        let dep_key = crate::metadata::DependencyKey::from(&key);
        let gaps = self.dependency_manager().missing_versions_for(&dep_key);
        self.audit_gaps(gaps, mode).await
    }

    /// [`Self::trigger_dependency_audit`] over every gap the dependency manager knows of.
    async fn trigger_dependency_audit_all_registered(&self) -> Result<AuditReport, Error> {
        self.trigger_dependency_audit_all_registered_with(AuditMode::Expire).await
    }

    /// [`Self::trigger_dependency_audit_all_registered`] with an explicit [`AuditMode`].
    async fn trigger_dependency_audit_all_registered_with(
        &self,
        mode: AuditMode,
    ) -> Result<AuditReport, Error> {
        let gaps = self.dependency_manager().missing_versions();
        self.audit_gaps(gaps, mode).await
    }

    /// Audit every stored keyed value under `root` — the whole store for `Key::new()` — without
    /// evaluating anything. Typically called once, right after the environment is built, by an
    /// application that runs the default trusting policy (`DependencyAuditPolicy::Explicit`) but
    /// wants a clean start: at start the dependency manager knows only command versions, so
    /// [`Self::trigger_dependency_audit_all_registered`] would check almost nothing.
    ///
    /// Every stored `Ready` or `Override` value with dependency records is resolved through the
    /// stored-records walk ([`Self::stored_dependency_state`]), sharing one memo, so each stored
    /// value's metadata is read once. A stale one is, in [`AuditMode::Expire`], persisted
    /// `Expired` with `ExpiryReason::Direct { cause: ExpiryCause::StaleDependency { dependency } }`
    /// and its registered dependents are cascaded; in [`AuditMode::ReportOnly`] it is only
    /// reported, and nothing is registered or written. A confirmed one is registered, as on any
    /// walk, so the managers start out knowing it.
    ///
    /// `checked` lists the audited keys, `expired` the stale ones expired (cascaded dependents
    /// are expired too, but only the stale stored values are listed), and `findings` one entry per
    /// stale value: the dependency that broke it, with the version the value recorded for that
    /// dependency when it is a direct one (`Version::unknown()` otherwise). A listing error is
    /// returned; a value whose metadata cannot be read is skipped.
    async fn trigger_dependency_audit_store(
        &self,
        root: &Key,
        mode: AuditMode,
    ) -> Result<AuditReport, Error> {
        let store = self.try_get_envref()?.get_async_store();
        let keys = if store.is_dir(root).await? {
            store.listdir_keys_deep(root).await?
        } else {
            vec![root.clone()]
        };
        let mut report = AuditReport::default();
        let mut memo = StoredWalkMemo::new(match mode {
            AuditMode::Expire => true,
            AuditMode::ReportOnly => false,
        });
        for key in keys {
            let Ok(metadata) = store.get_metadata(&key).await else {
                continue;
            };
            match metadata.status() {
                Status::Ready | Status::Override => {}
                Status::None
                | Status::Recipe
                | Status::Directory
                | Status::Submitted
                | Status::Dependencies
                | Status::Processing
                | Status::Partial
                | Status::Error
                | Status::Storing
                | Status::Expired
                | Status::Source
                | Status::Cancelled
                | Status::Volatile => continue,
            }
            if metadata.get_dependencies().is_empty() {
                continue;
            }
            let dep_key = crate::metadata::DependencyKey::from(&key);
            report.checked.push(dep_key.clone());
            match stored_dependency_walk(self, &dep_key, &mut memo).await {
                StoredDependencyState::Stale { dependency, .. } => {
                    let expected = metadata
                        .get_dependencies()
                        .iter()
                        .find(|record| record.key == dependency)
                        .map(|record| record.version)
                        .unwrap_or_else(Version::unknown);
                    report.findings.push(AuditFinding::new(
                        dependency.clone(),
                        dep_key.clone(),
                        expected,
                        Version::unknown(),
                    ));
                    match mode {
                        AuditMode::Expire => {
                            let cause = ExpiryCause::StaleDependency { dependency };
                            expire_stored_copy(
                                self,
                                store.clone(),
                                &key,
                                &ExpiryReason::Direct {
                                    cause: cause.clone(),
                                },
                            )
                            .await;
                            report.expired.push(dep_key.clone());
                            self.cascade_expire_dependents(&dep_key, cause).await;
                        }
                        AuditMode::ReportOnly => {}
                    }
                }
                StoredDependencyState::Known(_)
                | StoredDependencyState::Confirmed(_)
                | StoredDependencyState::Unresolvable => {}
            }
        }
        Ok(report)
    }

    /// Resolve each gap through [`Self::dependency_version`] and compare it with what the
    /// dependents recorded.
    ///
    /// In [`AuditMode::Expire`] the answer goes through `DependencyManager::audit_version`, which
    /// records the version and expires every dependent that does not positively match — also on a
    /// first observation, which `register_version` would treat as "no change". In
    /// [`AuditMode::ReportOnly`] it goes through `stale_edges`, which registers and expires
    /// nothing.
    ///
    /// The audit reaches the dependents loaded in this process. One loaded later is not missed:
    /// the current version stays in the version map, and the check in `try_fast_track` refuses
    /// the stale copy.
    ///
    /// The gap list is a snapshot and the graph may change under it. That is fine for a
    /// policy-triggered operation, and deliberately takes no lock: locking here would put
    /// contention on the cascade path to protect an operation that tolerates being slightly out
    /// of date.
    async fn audit_gaps(
        &self,
        gaps: Vec<crate::metadata::DependencyKey>,
        mode: AuditMode,
    ) -> Result<AuditReport, Error> {
        let mut report = AuditReport::default();
        let mut memo = StoredWalkMemo::new(match mode {
            AuditMode::Expire => true,
            AuditMode::ReportOnly => false,
        });
        for dep_key in gaps {
            report.checked.push(dep_key.clone());
            // Not store-resolvable (a command dependency, say): the manager holds those
            // authoritatively already and there is nothing to resolve from a store.
            if !dep_key.is_store_resolvable() {
                continue;
            }
            // A gap whose stored version is unchanged can still be stale because of something it
            // depends on: the stored-records walk looks upstream, which a version comparison
            // cannot.
            match stored_dependency_walk(self, &dep_key, &mut memo).await {
                StoredDependencyState::Stale { dependency, .. } => {
                    // Every dependent expecting a concrete version of the gap is stale with it.
                    let findings = self
                        .dependency_manager()
                        .stale_edges(&dep_key, Version::unknown())
                        .await;
                    report.findings.extend(findings);
                    match mode {
                        AuditMode::Expire => {
                            let expired = self.dependency_manager().expire(&dep_key).await;
                            report.expired.extend(
                                expired.keys.iter().map(|expired_key| expired_key.key.clone()),
                            );
                            self.expire_dependencies_result(
                                expired,
                                ExpiryCause::StaleDependency { dependency },
                            )
                            .await;
                        }
                        AuditMode::ReportOnly => {}
                    }
                    continue;
                }
                StoredDependencyState::Known(_)
                | StoredDependencyState::Confirmed(_)
                | StoredDependencyState::Unresolvable => {}
            }
            let found = self.dependency_version(&dep_key).await?;
            match mode {
                AuditMode::Expire => {
                    let (expired, findings) =
                        self.dependency_manager().audit_version(&dep_key, found).await;
                    report.findings.extend(findings);
                    report
                        .expired
                        .extend(expired.keys.iter().map(|expired_key| expired_key.key.clone()));
                    self.expire_dependencies_result(expired, ExpiryCause::Audit { found })
                        .await;
                }
                AuditMode::ReportOnly => {
                    let findings = self.dependency_manager().stale_edges(&dep_key, found).await;
                    report.findings.extend(findings);
                }
            }
        }
        Ok(report)
    }

    /// The current version of a store-resolvable dependency key, **without evaluating**.
    ///
    /// `-R/` keys answer [`Self::version`]. `-R-dir/` keys answer the listing version of the
    /// directory (`DependencyManager::listing_version` over [`Self::listdir`]). `-R-recipe/` keys
    /// answer the version of the recipe the provider resolves now (`recipes::recipe_version`,
    /// which also versions "no recipe"). Any other key answers
    /// `Version::unknown()` as well; callers ask `DependencyKey::is_store_resolvable` first.
    /// A store error stays `Err`.
    async fn dependency_version(
        &self,
        dep_key: &crate::metadata::DependencyKey,
    ) -> Result<Version, Error> {
        if dep_key.is_pure_key() {
            return match dep_key.key() {
                Ok(Some(key)) => self.version(&key).await,
                Ok(None) | Err(_) => Ok(Version::unknown()),
            };
        }
        if dep_key.is_dir_key() {
            return match dep_key.dir_key() {
                Ok(Some(dir)) => {
                    let names = self.listdir(&dir).await?;
                    Ok(crate::dependencies::DependencyManager::<E>::listing_version(&names))
                }
                Ok(None) | Err(_) => Ok(Version::unknown()),
            };
        }
        if dep_key.is_recipe_key() {
            return match dep_key.recipe_key() {
                Ok(Some(key)) => {
                    let envref = self.try_get_envref()?;
                    let recipe = envref
                        .get_recipe_provider()
                        .recipe_opt(&key, envref.clone())
                        .await?;
                    Ok(crate::recipes::recipe_version(recipe.as_ref()))
                }
                Ok(None) | Err(_) => Ok(Version::unknown()),
            };
        }
        Ok(Version::unknown())
    }

    /// The dependency manager's view of `dep_key`, completed from stored dependency records where
    /// it has none.
    ///
    /// A version the manager holds is authoritative (`Known`): while a manager runs it is the
    /// source of truth. Otherwise the key's stored metadata is read and each recorded dependency
    /// is checked the same way, recursively: against a known version with `Version::matches`,
    /// against a stored one with equality. A recorded `Version::unknown()` is compatible and is not
    /// followed. A value whose records all hold is registered — its version observed and its edges
    /// loaded — so it is read at most once per process (`Confirmed`). One whose records do not is
    /// `Stale`, naming the dependency that broke, and nothing is registered for it.
    ///
    /// Metadata only: nothing is evaluated and no value is read. Infallible: a store error is
    /// `Unresolvable`, as is a key with no durable version.
    async fn stored_dependency_state(
        &self,
        dep_key: &crate::metadata::DependencyKey,
    ) -> StoredDependencyState {
        let mut memo = StoredWalkMemo::new(true);
        stored_dependency_walk(self, dep_key, &mut memo).await
    }

    /// Recompute and register the listing version of `dir` **iff** the dependency manager
    /// already holds one (something depends on the listing); cascades with
    /// `ExpiryCause::Updated` when it moved. Then the same for the folders above `dir`, as far as
    /// the write can have changed their membership.
    ///
    /// Called after every manager-mediated write or removal, with the written key's parent. A
    /// write that creates `dir` adds it to the listing of its parent, and a removal that empties
    /// it may drop it there, so the refresh walks towards the root
    /// (`specs/design/new-folder-write-ancestor-listing-refresh/`). It climbs past a registered
    /// level only when that level's old or new listing is empty (the level may have been created
    /// or removed), and past an unregistered level only when some higher level is registered;
    /// otherwise it stops. An ordinary write into an existing, non-empty folder therefore still
    /// reads one listing, and a write under no registered listing reads none. The emptiness test
    /// reads the merged listing ([`Self::listdir`]); it stands for the stored one because the
    /// in-tree recipe providers list names in a folder only from a file stored in that folder
    /// (`recipes.yaml`, `*.manifest.yaml`). A provider listing names in a folder with no stored
    /// file breaks that (`RECIPE-ONLY-FOLDER-NAMES-HIDE-A-CREATED-FOLDER-FROM-ITS-PARENT`). Levels
    /// found unregistered on the way to the nearest registered ancestor are looked up once, so a
    /// deep new path costs version-map reads linear in its depth.
    ///
    /// Each visited level first tells the recipe provider that it changed
    /// ([`AsyncRecipeProvider::directory_changed`]), so a provider caching directory-derived
    /// state drops it. A level nobody depends on costs version-map reads only. It never takes
    /// `key_mutation_lock`, so it is safe to call with that lock held. A `listdir` error is
    /// reported with `eprintln!` and ends the walk: the write it follows stands, and a failed
    /// refresh must not undo it.
    async fn refresh_listing_version(&self, dir: &Key) {
        let empty_listing = crate::dependencies::DependencyManager::<E>::listing_version(&[]);
        let mut level = dir.clone();
        // The registered ancestor found from an unregistered level: the levels below it were
        // just looked up and found unregistered, so they are climbed without a second lookup,
        // which keeps a deep new path linear in its depth.
        let mut registered_above: Option<Key> = None;
        loop {
            self.get_recipe_provider().directory_changed(&level).await;
            if &level == dir {
                // The write may have edited the recipes of this folder (`recipes.yaml`, a
                // manifest): re-resolve those that something depends on. First level only — a
                // recipe-defining file defines the recipes of its own folder.
                refresh_recipe_versions(self, &level).await;
            }
            let between = match &registered_above {
                Some(ancestor) => ancestor != &level,
                None => false,
            };
            let climb = if between {
                true
            } else {
                registered_above = None;
                let dep_key = crate::metadata::DependencyKey::from_dir_key(&level);
                match self.dependency_manager().get_version(&dep_key).await {
                    Some(old) => match refresh_one_listing(self, &level, &dep_key).await {
                        Some(now_empty) => old == empty_listing || old.is_unknown() || now_empty,
                        None => false,
                    },
                    None => {
                        registered_above = nearest_registered_ancestor_listing(self, &level).await;
                        registered_above.is_some()
                    }
                }
            };
            if !climb || level.is_empty() {
                return;
            }
            level = level.parent();
        }
    }

    /// The authoritative version of a keyed asset, **without evaluating it**.
    ///
    /// Three sources, in order:
    ///
    /// 1. a live asset registered for `key`, *if it has a version yet* — an asset that is
    ///    mid-evaluation does not, and must not shadow the durable answer below;
    /// 2. otherwise, the store's metadata for `key`, if it holds any;
    /// 3. otherwise [`Version::unknown()`] (0) — the key has no durable version.
    ///
    /// This never evaluates and never submits, for the same reason [`Self::owned_key_asset`] does
    /// not (`specs/design/keyed-recipe-ownership/`): asking a question about an asset must not be
    /// able to run it, or an inline manager recurses until the stack is gone. It reads
    /// `lookup_key_asset`, a map read, and at most one metadata read.
    ///
    /// A version is read from **metadata only**, never from the value — so a key whose data has
    /// been deleted but whose stored metadata remains still answers. That is deliberate and load-bearing:
    /// it is what lets a user delete large intermediates and keep the results that were derived
    /// from them.
    ///
    /// `Ok(Version::unknown())` and `Err` are different answers and stay different: a store that
    /// fails to read is not a key without a version, and collapsing them would expire dependents on a transient
    /// store error. `contains` is asked first for exactly this reason, since
    /// [`AsyncStore::get_metadata`](crate::store::AsyncStore::get_metadata) reports a missing key as `Err`.
    async fn version(&self, key: &Key) -> Result<Version, Error> {
        if let Some(asset) = self.lookup_key_asset(key) {
            if let Some(version) = asset.get_metadata().await?.version() {
                return Ok(version);
            }
        }
        let store = self.try_get_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Ok(Version::unknown());
        }
        Ok(store
            .get_metadata(key)
            .await?
            .version()
            .unwrap_or_else(Version::unknown))
    }

    /// The recipe provider (via the environment).
    fn get_recipe_provider(&self) -> Arc<dyn AsyncRecipeProvider<E>> {
        self.get_envref().get_recipe_provider()
    }

    /// Create a temporary (non-addressable) asset owned by this manager.
    fn create_temporary_asset(&self) -> AssetRef<E>;

    /// Idempotent, synchronous startup: registers command metadata and implementation versions
    /// into the dependency manager.
    ///
    /// Called from [`Environment::init_with_envref`] before any [`EnvRef`] is observable, which is
    /// what makes the returned reference ready to evaluate. Synchronous because the work is
    /// uncontended in-memory map writes: at startup the version map is empty, every key inserts
    /// vacant, and no cascade can fire. No store is touched.
    ///
    /// Fallible although neither built-in manager can fail today. The `Result` is reserved for a
    /// manager whose startup genuinely can fail — one restoring a persisted dependency graph from
    /// a store — because adding it later would be a breaking change. Do not "simplify" it away.
    ///
    /// Required. An implementation must call `self.refresh_command_versions()?` (its result is
    /// empty at first startup) and then record that it has started, so `is_started` reports true.
    fn start(&self) -> Result<(), Error>;

    /// Re-read the command metadata registry and re-register versions.
    ///
    /// **Not** a readiness operation, and deliberately separate from [`Self::start`]: it exists so
    /// a command registered or a metadata edit made *after* construction is reflected in the
    /// dependency graph. Callable any number of times.
    ///
    /// Returns the dependency keys whose version changed, which are exactly the keys whose
    /// dependents must be expired. It does not expire them itself, because cascade expiration is
    /// asynchronous; [`Self::refresh_command_versions_and_expire`] is the companion that does.
    fn refresh_command_versions(&self) -> Result<Vec<crate::metadata::DependencyKey>, Error> {
        let envref = self.try_get_envref()?;
        let cmr = envref.get_command_metadata_registry();
        Ok(load_command_versions_sync(self.dependency_manager(), cmr))
    }

    /// [`Self::refresh_command_versions`], then cascade-expire everything it reports.
    ///
    /// This is the hook dynamic command registration needs: a changed version invalidates every
    /// asset built against the old command.
    async fn refresh_command_versions_and_expire(&self) -> Result<(), Error> {
        for key in self.refresh_command_versions()? {
            // Read before the cascade, which drops the root's version from the map.
            let version = self
                .dependency_manager()
                .get_version(&key)
                .await
                .unwrap_or(Version::unknown());
            self.cascade_expire_dependents(&key, ExpiryCause::Updated { version })
                .await;
        }
        Ok(())
    }

    /// Whether [`Self::start`] has completed at least once.
    ///
    /// The observable readiness boundary. True the instant `Environment::to_ref` or
    /// `EnvironmentBuilder::build` returns.
    fn is_started(&self) -> bool;

    /// Schedule expiration tracking for a Ready asset. Immediate managers no-op (lazy check).
    fn track_expiration(&self, asset_ref: &AssetRef<E>, expiration_time: &ExpirationTime);

    /// Remove an expired `AssetRef` from this manager's in-memory maps (used by the
    /// expiration monitor, reached generically via `envref.get_asset_manager()`).
    async fn remove_expired_from_maps(
        &self,
        asset_id: u64,
        query: Option<&Query>,
        key: Option<&Key>,
    ) -> bool;

    // --- shared default methods (identical for all managers; see Q1) ---

    /// Record why `subject` expired: set the expiry reason on `metadata` and append its log entry.
    ///
    /// **Every** route into `Expired` calls this, for every expired asset, live or stored-only. It
    /// is called while the asset's `data` write lock is held, so it is synchronous and must not
    /// block, and it must not reach any asset or lock. `subject` is the expired asset's key, or
    /// its query when it has none — never its runtime id.
    ///
    /// The default sets [`Metadata::set_expiry_reason`] and appends [`ExpiryReason::log_entry`].
    /// Legacy metadata is left untouched, as every other best-effort metadata write leaves it.
    /// Override it to change the wording or levels, add fields, or forward the event.
    fn record_expiry(&self, metadata: &mut Metadata, subject: &str, reason: &ExpiryReason) {
        match metadata {
            Metadata::MetadataRecord(_) => {
                let _ = metadata.set_expiry_reason(reason.clone());
                let _ = metadata.add_log_entry(reason.log_entry(subject));
            }
            Metadata::LegacyMetadata(_) => {}
        }
    }

    /// Publish `version` as the current version of `dep_key`, and cascade-expire every dependent
    /// that recorded a different one (cause `Updated { version }`).
    ///
    /// The primitive a manager's `set_binary` / `set_state` calls after the new content is
    /// durable, so that dependents of the written key are expired with the reason recorded through
    /// [`Self::record_expiry`]. It touches the dependency graph only; it does not write the store
    /// and does not take [`KeyMutationAccess::key_mutation_lock`], so it is safe to call with that
    /// lock held. Publishing an unchanged version expires nothing.
    async fn publish_version(
        &self,
        dep_key: &crate::metadata::DependencyKey,
        version: Version,
    ) {
        let expired = self
            .dependency_manager()
            .register_written_version(dep_key, version)
            .await;
        self.expire_dependencies_result(expired, ExpiryCause::Updated { version })
            .await;
    }

    /// Register an asset a write installed, and the dependency records in its metadata, in the
    /// dependency graph, so it is expired when one of its dependencies changes later.
    ///
    /// The primitive an external manager's `set_state` calls once the installed asset is mapped,
    /// as the built-in managers do; `version` is the installed version, the cause recorded on
    /// anything the registration finds stale. Only `Ready`, `Source` and `Override` assets are
    /// registered. The installed key's previous incoming edges are replaced by the records in the
    /// new metadata, so a dependency the new value no longer lists stops expiring it. Like
    /// [`Self::publish_version`] it touches the graph only and may be called with
    /// [`KeyMutationAccess::key_mutation_lock`] held.
    async fn track_installed(&self, asset: &AssetRef<E>, version: Version) {
        let expired = self.dependency_manager().track_replacing_asset(asset).await;
        self.expire_dependencies_result(expired, ExpiryCause::Updated { version })
            .await;
    }

    /// Cascade-expire all dependents of a changed dependency key, with the root `cause`.
    async fn cascade_expire_dependents(
        &self,
        dep_key: &crate::metadata::DependencyKey,
        cause: ExpiryCause,
    ) {
        let expired = self.dependency_manager().expire(dep_key).await;
        self.expire_dependencies_result(expired, cause).await;
    }

    /// Apply an `ExpiredDependents` result: expire keyed and untracked assets, recording
    /// `Cascaded { cause, root: expired.root, via }` on each.
    ///
    /// A key with no registered asset — a `cached: false` key is never registered — is expired in
    /// the store instead: its stored metadata is marked `Expired`, exactly as
    /// `mark_expired_status` would persist it for a registered one. Without that, the stored copy
    /// stays `Ready` and a fresh process fast-tracks it on data the graph knows is stale.
    ///
    /// [`DependencyManager::expire`](crate::dependencies::DependencyManager::expire) reports the
    /// root key itself among the expired keys. The root is not its own dependent, so it gets
    /// `Direct { cause }` rather than a cascade from itself; in practice its caller has already
    /// expired it, and an asset that is already `Expired` keeps the reason it has (only a
    /// transition records).
    async fn expire_dependencies_result(
        &self,
        expired: crate::dependencies::ExpiredDependents<E>,
        cause: ExpiryCause,
    ) {
        let reason_for = |via: &crate::metadata::DependencyKey,
                          key: Option<&crate::metadata::DependencyKey>|
         -> ExpiryReason {
            match &expired.root {
                Some(root) if key == Some(root) => ExpiryReason::Direct {
                    cause: cause.clone(),
                },
                Some(root) => ExpiryReason::Cascaded {
                    cause: cause.clone(),
                    root: root.clone(),
                    via: via.clone(),
                },
                // Only `ExpiredDependents::new()` has no root, and it is empty; were one ever
                // non-empty, the dependency it was reached through is the best root available.
                None => ExpiryReason::Cascaded {
                    cause: cause.clone(),
                    root: via.clone(),
                    via: via.clone(),
                },
            }
        };
        for expired_key in &expired.keys {
            if let Ok(k) = Key::try_from(&expired_key.key) {
                let reason = reason_for(&expired_key.via, Some(&expired_key.key));
                if let Some(ar) = self.lookup_key_asset(&k) {
                                    // A running dependent is superseded rather than refused
                    // (`specs/design/cancel-superseded-evaluations/`).
                    if is_content_change(&cause) {
                        let new_version =
                            changed_version(&cause, &expired_key.via, expired.root.as_ref());
                        supersede_key_asset(self, &k, ar, &expired_key.via, new_version, reason)
                            .await;
                    } else if !ar.mark_stale_if_running(&expired_key.via, None).await {
                        // Not a change of content (a deadline, an explicit expiry, an audit, a
                        // removal): a running dependent keeps the stale-dependency policy and
                        // finishes `Expired`; anything else expires as before.
                        let _ = ar.expire_without_cascade(reason).await;
                    }
                } else if let Ok(envref) = self.try_get_envref() {
                    // Teardown: no environment, no stored copy to reach.
                    expire_stored_copy(self, envref.get_async_store(), &k, &reason).await;
                }
            }
        }
        for (weak_ref, via) in &expired.assets {
            if let Some(ar) = weak_ref.upgrade() {
                // A running non-keyed asset is not cancelled: nothing else asks for it by key,
                // and its caller decides. If it consumed `via`, it finishes `Expired`.
                let new_version = changed_version(&cause, via, expired.root.as_ref());
                if !ar.mark_stale_if_running(via, new_version).await {
                    let _ = ar.expire_without_cascade(reason_for(via, None)).await;
                }
            }
        }
    }

    /// Apply an outside change to `key`'s stored value (Part G): `recorded` is the stored metadata
    /// the decision was made on, `actual` the content hash of the bytes now stored.
    ///
    /// - `AcceptAsInput` / `ConvertToOverride`: the version becomes `actual` (and a conversion sets
    ///   `Override`) in the sidecar, with a warning in the asset's log — except for an
    ///   `AcceptAsInput` whose recorded version was 0, a file with no metadata and no recipe, which
    ///   is adopted in memory only and writes nothing. `actual` is then recorded in the version map
    ///   and every dependent that recorded anything else is expired with
    ///   `Cascaded { UpdatedInStore { actual }, root: key, via }`. The map is updated as an audit
    ///   updates it, not as `register_version` does, because after a restart this is the first
    ///   version the map sees for `key`, which `register_version` would take as "no change".
    /// - `Delete`: the data and metadata are removed from the store, reported on stderr (the
    ///   metadata that would hold a log line is gone), and the dependents are expired with
    ///   `cascade_expire_dependents(key, UpdatedInStore { actual })`.
    ///
    /// Runs under `key_mutation_lock`, and does nothing when the change has already been applied —
    /// by a concurrent reader of the same key, or earlier in this process — or when the stored
    /// entry is no longer the one the decision was made on. **Never call it while holding an
    /// asset's `data` lock**: keyed mutations take `key_mutation_lock` first and asset locks
    /// second, so that would invert the order.
    ///
    /// A store write that fails — a read-only store — is reported on stderr and the result is
    /// kept in memory: the version map and the cascade still happen, and the next process detects
    /// the change again. Only a failure to re-read the stored metadata is returned as `Err`; by
    /// then nothing has changed.
    async fn apply_external_change(
        &self,
        key: &Key,
        recorded: &Metadata,
        actual: Version,
        action: ExternalChangeAction,
    ) -> Result<(), Error> {
        let store = self.try_get_envref()?.get_async_store();
        let dep_key = crate::metadata::DependencyKey::from(key);
        let recorded_version = recorded.version().unwrap_or_else(Version::unknown);
        let _mutation = self.key_mutation_lock().lock().await;

        let dm = self.dependency_manager();
        if dm.get_version(&dep_key).await == Some(actual) {
            return Ok(()); // applied earlier in this process (possibly in memory only)
        }
        if !store.contains(key).await? {
            return Ok(()); // removed since it was read
        }
        let mut current = store.get_metadata(key).await?;
        let stored_version = current.version().unwrap_or_else(Version::unknown);
        if stored_version == actual || stored_version != recorded_version {
            // Already applied by another reader, or rewritten since the read: either way the
            // stored version is no longer the one this decision was about.
            return Ok(());
        }

        match &action {
            ExternalChangeAction::AcceptAsInput { .. }
            | ExternalChangeAction::ConvertToOverride { .. } => {
                if external_change_writes_sidecar(recorded_version, &action) {
                    adopt_external_change(&mut current, key, recorded_version, &action);
                    if let Err(e) = store.set_metadata(key, &current).await {
                        eprintln!(
                            "Content of {key} changed outside Liquers; the new version could not \
                             be written to the store, so it is kept in memory only: {e}"
                        );
                    }
                }
                let (expired, _findings) = dm.audit_version(&dep_key, actual).await;
                self.expire_dependencies_result(expired, ExpiryCause::UpdatedInStore { actual })
                    .await;
            }
            ExternalChangeAction::Delete => {
                match store.remove(key).await {
                    Ok(()) => eprintln!(
                        "Content of {key} changed outside Liquers; deleted as corrupted \
                         (external_change: corrupted), so its recipe recomputes it"
                    ),
                    Err(e) => eprintln!(
                        "Content of {key} changed outside Liquers and is treated as corrupted, \
                         but it could not be deleted from the store: {e}"
                    ),
                }
                self.cascade_expire_dependents(&dep_key, ExpiryCause::UpdatedInStore { actual })
                    .await;
                // Holds `key_mutation_lock`; safe, because the refresh does not take it.
                self.refresh_listing_version(&key.parent()).await;
            }
        }
        Ok(())
    }

    /// Re-hash every stored value under `key` (recursively when `deep`; `key` itself when it is
    /// not a directory), compare it with its recorded version, and apply the configured
    /// [`ExternalChangePolicy`] to each mismatch through [`Self::apply_external_change`] — or,
    /// in [`AuditMode::ReportOnly`], only report what would be done, writing and registering
    /// nothing.
    ///
    /// This is how an edit nobody has read yet is found; the Part B audit compares recorded
    /// versions only and cannot see it. A key whose store entry has metadata but no data object
    /// is `skipped`, not changed: deleting large intermediates while keeping their metadata is a
    /// supported workflow; every store reports it as `KeyNotFound` on `get_bytes`
    /// (`STORE_SEMANTICS.md` §8, `sidecar05`). An *empty* data object is bytes, and is checked.
    ///
    /// A live asset loaded before the edit still holds the old content; when a change is applied
    /// it is unmapped, so the next request reads the store. Under [`VersionVerification::Off`]
    /// nothing is hashed and the report is empty.
    async fn verify_stored_versions(
        &self,
        key: &Key,
        deep: bool,
        mode: AuditMode,
    ) -> Result<VersionVerificationReport, Error> {
        let mut report = VersionVerificationReport::default();
        let store = self.try_get_envref()?.get_async_store();
        // A mount may configure its own policy, so the manager's `Off` cannot end the sweep here;
        // each key is checked against its own policy below.
        let keys = if store.is_dir(key).await? {
            if deep {
                store.listdir_keys_deep(key).await?
            } else {
                store.listdir_keys(key).await?
            }
        } else {
            vec![key.clone()]
        };
        for key in keys {
            if store.is_dir(&key).await? {
                continue;
            }
            match effective_version_verification(self, &key) {
                VersionVerification::Off => continue,
                VersionVerification::OnRead => {}
            }
            if !store.contains(&key).await? {
                report.skipped.push(key);
                continue;
            }
            let metadata = store.get_metadata(&key).await?;
            let recorded = metadata.version().unwrap_or_else(Version::unknown);
            if !external_change_checked(metadata.status(), recorded) {
                report.skipped.push(key);
                continue;
            }
            // A metadata-only entry has no data object, and every store says so with
            // `KeyNotFound` (`STORE_SEMANTICS.md` §8, `sidecar05`): nothing to hash, so skip it.
            // Empty bytes are content and are checked.
            let bytes = match store.get_bytes(&key).await {
                Ok(bytes) => bytes,
                Err(e) if e.error_type == ErrorType::KeyNotFound => {
                    report.skipped.push(key);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let Some((actual, action)) =
                decide_external_change(self, &key, &bytes, &metadata).await?
            else {
                report.verified.push(key);
                continue;
            };
            report.changed.push((key.clone(), action.clone()));
            match mode {
                AuditMode::ReportOnly => {}
                AuditMode::Expire => {
                    self.apply_external_change(&key, &metadata, actual, action)
                        .await?;
                    if let Some(asset) = self.lookup_key_asset(&key) {
                        let stale = asset.status().await.has_data()
                            && asset.get_metadata().await?.version() != Some(actual);
                        if stale {
                            let _mutation = self.key_mutation_lock().lock().await;
                            self.untrack_expiration(asset.id());
                            self.remove_key_asset_if(&key, asset.id()).await;
                        }
                    }
                }
            }
        }
        Ok(report)
    }

    /// Register plan dependencies into the dependency manager.
    async fn register_plan_dependencies(
        &self,
        dependent_key: &Key,
        plan_deps: &[crate::dependencies::PlanDependency],
    ) -> Result<(), Error> {
        let dep_key = crate::metadata::DependencyKey::from(dependent_key);
        for plan_dep in plan_deps {
            // A dependency with no registered version still gets its edge, recording
            // `Version::unknown()`: the edge is what lets a later registration (a listing, a
            // value) expire this dependent, and what the audit resolves.
            let ver = self
                .dependency_manager()
                .get_version(&plan_dep.key)
                .await
                .unwrap_or_else(Version::unknown);
            if let Ok(expired) = self
                .dependency_manager()
                .add_dependency(&dep_key, &plan_dep.key, ver)
                .await
            {
                // `add_dependency` never expires anything; the cause is nominal.
                self.expire_dependencies_result(
                    expired,
                    ExpiryCause::Updated {
                        version: Version::unknown(),
                    },
                )
                .await;
            }
        }
        Ok(())
    }

    /// Recovery-only read for a KEYED asset: returns its state regardless of status — including
    /// `Status::Expired` — without submitting evaluation, without touching the dependency
    /// manager, and without registering the entry back into the manager's normal in-memory
    /// cache. `Ok(None)` if the key has no data-bearing state (in memory or in the store).
    async fn get_any_status(&self, key: &Key) -> Result<Option<State<E::Value>>, Error> {
        if let Some(asset_ref) = self.lookup_key_asset(key) {
            if !live_status_defers_to_store(asset_ref.status().await) {
                return Ok(asset_ref.get_any_status().await);
            }
            // A placeholder that has produced nothing yet (a concurrent `get` mapped it before
            // fast-tracking the stored value): the store decides, as in `remove`.
        }
        let store = self.try_get_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Ok(None);
        }
        // A contained key with no data object is a metadata-only entry (`sidecar05`): there is
        // no stored value to recover.
        let (binary, mut metadata) = match store.get(key).await {
            Ok(entry) => entry,
            Err(e) if e.error_type == ErrorType::KeyNotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        adopt_stored_status(self, key, &mut metadata).await?;
        if !metadata.status().has_data() {
            return Ok(None);
        }
        let type_identifier = metadata.type_identifier()?;
        let data_format = stored_data_format_at(key, &metadata, &type_identifier);
        let envref = self.try_get_envref()?;
        let value = deserialize_stored_value::<E>(
            &binary,
            &type_identifier,
            data_format.as_deref(),
            envref.get_type_registry(),
        )?;
        match value {
            Some(value) => {
                // Part G: the bytes are read anyway, so verify them, once they are known to be a
                // value (as the fast track does). No asset lock is held here.
                if !verify_store_read(self, key, &binary, &mut metadata).await? {
                    return Ok(None);
                }
                Ok(Some(State::from_parts(Arc::new(value), Arc::new(metadata))))
            }
            // Degraded: the caller asked for a value this environment cannot read from bytes.
            None => Err(degraded_value_error(
                key,
                &type_identifier,
                envref.get_type_registry(),
            )),
        }
    }

    /// Recovery-only binary read for a KEYED asset: returns its serialized form regardless of
    /// status — including `Status::Expired` — without submitting evaluation, without touching the
    /// dependency manager, and without registering the entry back into the manager's normal
    /// in-memory cache. `Ok(None)` if the key has no data-bearing content in memory or in store.
    ///
    /// The binary twin of [`Self::get_any_status`], and cheaper than it on the store path: the
    /// bytes are returned as read, with no `deserialize_stored_value` round-trip. That also makes
    /// it usable for a stored type this build cannot deserialize.
    async fn get_binary_any_status(
        &self,
        key: &Key,
    ) -> Result<Option<(Arc<Vec<u8>>, Arc<Metadata>)>, Error> {
        if let Some(asset_ref) = self.lookup_key_asset(key) {
            if !live_status_defers_to_store(asset_ref.status().await) {
                // Serializes on demand, so an in-memory expired asset holding a value but no
                // cached bytes is recoverable rather than reported absent.
                return asset_ref.get_binary_any_status().await;
            }
            // A placeholder that has produced nothing yet: the store decides, as in `remove`.
        }
        let store = self.try_get_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Ok(None);
        }
        // A contained key with no data object is a metadata-only entry (`sidecar05`): no bytes.
        let (binary, mut metadata) = match store.get(key).await {
            Ok(entry) => entry,
            Err(e) if e.error_type == ErrorType::KeyNotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        adopt_stored_status(self, key, &mut metadata).await?;
        // `has_data()` is the right question here — this asks whether the store entry holds a
        // value at all, not whether a reader may see it. That is the distinction from
        // `ReadExposure`, which gates reads.
        if !metadata.status().has_data() {
            return Ok(None);
        }
        // Part G: the bytes are read anyway, so verify them (no asset lock is held here).
        if !verify_store_read(self, key, &binary, &mut metadata).await? {
            return Ok(None);
        }
        Ok(Some((Arc::new(binary), Arc::new(metadata))))
    }

    /// Pin a KEYED asset's current value (whatever status it is in — `Ready`, `Expired`, etc.) as
    /// `Status::Override`, preserving the value without recomputation. Avoids double-
    /// serialization: if the value is already correctly persisted, only the metadata's status
    /// field is rewritten; if it was never serializable, nothing is written to the store; if the
    /// original save failed or was never attempted, a fresh persist is retried. Errors
    /// (`Error::key_not_found`) if there is no data-bearing state for `key` to promote.
    async fn to_override(&self, key: &Key) -> Result<(), Error> {
        if let Some(asset_ref) = self.lookup_key_asset(key) {
            asset_ref.to_override().await?;
            match asset_ref.persistence_status().await {
                PersistenceStatus::Persisted => {
                    let metadata = asset_ref.get_metadata().await?;
                    self.try_get_envref()?
                        .get_async_store()
                        .set_metadata(key, &metadata)
                        .await?;
                }
                PersistenceStatus::NonSerializable => {}
                PersistenceStatus::NotPersisted | PersistenceStatus::None => {
                    asset_ref.persist_with_status_tracking(false).await;
                }
            }
            return Ok(());
        }
        let store = self.try_get_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Err(Error::key_not_found(key));
        }
        let (_binary, mut metadata) = store.get(key).await?;
        if !metadata.status().has_data() {
            return Err(Error::key_not_found(key));
        }
        if metadata.status() == Status::Source {
            // A user value is already authoritative; as `AssetRef::to_override`, a no-op.
            return Ok(());
        }
        metadata.set_status(Status::Override)?;
        store.set_metadata(key, &metadata).await?;
        Ok(())
    }
}

/// Heap element for the expiration monitor priority queue.
/// Ordered by expiration time (ascending, earliest first), ties broken by asset_id.
/// Wrapped in `std::cmp::Reverse` for use in `BinaryHeap` (min-heap).
#[cfg(not(target_arch = "wasm32"))]
struct TimedAsset<E: Environment> {
    expiration: chrono::DateTime<chrono::Utc>,
    asset_id: u64,
    asset_ref: WeakAssetRef<E>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> PartialEq for TimedAsset<E> {
    fn eq(&self, other: &Self) -> bool {
        self.expiration == other.expiration && self.asset_id == other.asset_id
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> Eq for TimedAsset<E> {}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> PartialOrd for TimedAsset<E> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> Ord for TimedAsset<E> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.expiration
            .cmp(&other.expiration)
            .then(self.asset_id.cmp(&other.asset_id))
    }
}

/// Message for expiration monitor task
#[cfg(not(target_arch = "wasm32"))]
enum ExpirationMonitorMessage<E: Environment> {
    /// Track an asset for expiration
    Track {
        asset_ref: AssetRef<E>,
        expiration_time: ExpirationTime,
    },
    /// Untrack an asset by its unique id (e.g., removed or recalculated)
    Untrack { asset_id: u64 },
    /// Shut down the monitor task
    Shutdown,
}

/// Native queued asset manager with in-memory reuse, a bounded-concurrency job
/// queue, dependency tracking, store fast-track loading, and an expiration monitor.
///
/// Construction spawns the job-queue and expiration-monitor tasks and therefore
/// requires an active Tokio runtime. [`Self::new`] uses a job capacity of four;
/// [`Self::with_capacity`] selects another maximum. Call [`Self::shutdown`] for an
/// orderly stop when the environment's lifecycle does not simply drop the manager.
#[cfg(not(target_arch = "wasm32"))]
pub struct DefaultAssetManager<E: Environment> {
    id: std::sync::atomic::AtomicU64,
    /// Supplied at construction, so there is no unset state. Weak: the environment owns the
    /// manager, and a strong edge back would keep both alive forever
    /// (`specs/design/environment-manager-reference-cycle/`).
    envref: Weak<E>,
    /// Whether `start()` has completed at least once. An `AtomicBool` rather than a one-shot cell
    /// because `refresh_command_versions` must remain re-runnable.
    started: std::sync::atomic::AtomicBool,
    assets: scc::HashMap<Key, AssetRef<E>>,
    /// Serializes keyed map mutations with their durable store work.
    key_mutation_lock: tokio::sync::Mutex<()>,
    query_assets: scc::HashMap<Query, AssetRef<E>>,
    job_queue: Arc<JobQueue<E>>,
    /// Channel to send messages to the expiration monitor task
    monitor_tx: mpsc::UnboundedSender<ExpirationMonitorMessage<E>>,
    /// Runtime dependency graph for cascade expiration
    dependency_manager: crate::dependencies::DependencyManager<E>,
    dependency_audit: DependencyAuditPolicy,
    verify_versions: VersionVerification,
    external_change: ExternalChangePolicy,
    /// Caching strategies and the cut switch, read by the trait accessors
    /// (`specs/design/plan-policy/`).
    recipe_cache_strategy: CacheStrategy,
    query_cache_strategy: CacheStrategy,
    cut_predecessors: bool,
    /// The stale-run policy (`specs/design/cancel-superseded-evaluations/`).
    stale_run_cancel_window: std::time::Duration,
    detached_runs: DetachedRuns<E>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> DefaultAssetManager<E> {
    /// Runs a dependency claimed from a local queue in a task of its own, and waits for it.
    ///
    /// The run borrows the waiting dependent's job slot, as an inline run did, so slot accounting
    /// is unchanged. Running it in its own task keeps each link of a dependency chain on its own
    /// stack, so evaluation depth does not grow with the chain
    /// (`dependency-resolved-once-per-evaluation`). If the dependent is dropped while waiting, the
    /// child is detached and finishes on its own, instead of being interrupted and re-parked. A
    /// panicking command does not unwind here — [`AssetRef::compute`] turns it into the asset's
    /// error — so the claim's `Drop` re-park covers only a panic in the harness itself. Like a job started by `JobQueue::try_to_start_immediately`, the child's undrained
    /// local dependencies are re-parked when it finishes.
    async fn run_claimed_in_own_task(&self, dependency: AssetRef<E>, claim: RunClaim<E>) {
        let queue = self.job_queue.clone();
        let handle = tokio::spawn(async move {
            let _ = dependency.run(None).await;
            for child in queue.take_local_dependencies(dependency.id()).await {
                let _ = queue.repark_as_submitted(&child).await;
            }
            // After the re-parks, which the claim's environment pin keeps alive.
            claim.complete();
        });
        let _ = handle.await;
    }

    /// Sets the policies read by the trait accessors. Called by the builder before sharing.
    pub(crate) fn with_policies(
        mut self,
        options: &crate::environment_builder::AssetManagerOptions,
    ) -> Self {
        self.dependency_audit = options.dependency_audit;
        self.verify_versions = options.verify_versions;
        self.external_change = options.external_change;
        self.recipe_cache_strategy = options.recipe_cache_strategy;
        self.query_cache_strategy = options.query_cache_strategy;
        self.cut_predecessors = options.cut_predecessors();
        self.stale_run_cancel_window = options.stale_run_cancel_window();
        self
    }

    /// Atomically claims an empty keyed asset slot.
    pub(crate) async fn try_insert_key_asset(&self, key: &Key, asset: AssetRef<E>) -> bool {
        self.assets.insert_async(key.clone(), asset).await.is_ok()
    }

    /// Constructs a default asset manager for an environment that already exists.
    ///
    /// Spawns the job-queue and expiration-monitor tasks, so it requires an active Tokio runtime.
    pub fn new(envref: EnvRef<E>) -> Self {
        Self::with_capacity(envref, 4)
    }

    /// Constructs a default asset manager with a custom job capacity.
    pub fn with_capacity(envref: EnvRef<E>, capacity: usize) -> Self {
        let job_queue = Arc::new(JobQueue::new(capacity));
        let (monitor_tx, monitor_rx) = mpsc::unbounded_channel();
        let manager = DefaultAssetManager {
            id: std::sync::atomic::AtomicU64::new(1000),
            envref: Arc::downgrade(&envref.0),
            started: std::sync::atomic::AtomicBool::new(false),
            assets: scc::HashMap::new(),
            key_mutation_lock: tokio::sync::Mutex::new(()),
            query_assets: scc::HashMap::new(),
            job_queue: job_queue.clone(),
            monitor_tx,
            dependency_manager: crate::dependencies::DependencyManager::new(),
            dependency_audit: DependencyAuditPolicy::default(),
            verify_versions: VersionVerification::default(),
            external_change: ExternalChangePolicy::default(),
            recipe_cache_strategy: CacheStrategy::default(),
            query_cache_strategy: CacheStrategy::default(),
            cut_predecessors: true,
            stale_run_cancel_window: std::time::Duration::from_millis(
                crate::environment_builder::DEFAULT_STALE_RUN_CANCEL_WINDOW_MS,
            ),
            detached_runs: DetachedRuns::new(),
        };
        tokio::spawn(async move {
            job_queue.run().await;
        });
        tokio::spawn(Self::run_expiration_monitor(monitor_rx));
        manager
    }

    /// Shut down background manager tasks.
    pub fn shutdown(&self) {
        self.job_queue.shutdown();
        let _ = self.monitor_tx.send(ExpirationMonitorMessage::Shutdown);
    }

    /// Expiration monitor task: manages a priority queue of pending expirations.
    /// Uses tokio::select! to either process messages or fire the next expiration.
    ///
    /// Note: ExpirationTime::Immediately is NOT tracked by the monitor because
    /// assets with Immediately expiration are treated as volatile and never reach Ready status.
    async fn run_expiration_monitor(mut rx: mpsc::UnboundedReceiver<ExpirationMonitorMessage<E>>) {
        use std::cmp::Reverse;
        use std::collections::{BinaryHeap, HashMap};

        // Min-heap of assets ordered by expiration time (soonest first via Reverse)
        let mut heap: BinaryHeap<Reverse<TimedAsset<E>>> = BinaryHeap::new();
        // Canonical active deadline per asset id (earliest-deadline-wins).
        // Heap entries are advisory and validated against this map at fire time.
        let mut active_deadline_by_id: HashMap<u64, chrono::DateTime<chrono::Utc>> = HashMap::new();

        loop {
            let next_expiry = heap.peek().map(|Reverse(t)| t.expiration);

            if let Some(next_dt) = next_expiry {
                let now = chrono::Utc::now();
                let sleep_duration = if next_dt > now {
                    (next_dt - now)
                        .to_std()
                        .unwrap_or(std::time::Duration::from_millis(100))
                } else {
                    std::time::Duration::from_millis(0)
                };

                tokio::select! {
                    msg = rx.recv() => {
                        match msg {
                            Some(ExpirationMonitorMessage::Track { asset_ref, expiration_time }) => {
                                if let ExpirationTime::At(dt) = expiration_time {
                                    let asset_id = asset_ref.id();
                                    let should_update = match active_deadline_by_id.get(&asset_id) {
                                        Some(existing) => dt < *existing,
                                        None => true,
                                    };
                                    if should_update {
                                        active_deadline_by_id.insert(asset_id, dt);
                                        heap.push(Reverse(TimedAsset {
                                            expiration: dt,
                                            asset_id,
                                            asset_ref: asset_ref.downgrade(),
                                        }));
                                    }
                                }
                            }
                            Some(ExpirationMonitorMessage::Untrack { asset_id }) => {
                                active_deadline_by_id.remove(&asset_id);
                            }
                            Some(ExpirationMonitorMessage::Shutdown) | None => {
                                return;
                            }
                        }
                    }
                    _ = tokio::time::sleep(sleep_duration) => {
                        // Fire all entries whose expiration time has passed
                        while let Some(Reverse(timed)) = heap.peek() {
                            if timed.expiration <= chrono::Utc::now() {
                                let Reverse(timed) = match heap.pop() {
                                    Some(r) => r,
                                    None => break, // heap was non-empty at peek; safe fallback
                                };

                                // Stale heap entries are ignored; canonical map is authoritative.
                                if !matches!(
                                    active_deadline_by_id.get(&timed.asset_id),
                                    Some(active) if *active == timed.expiration
                                ) {
                                    continue;
                                }
                                active_deadline_by_id.remove(&timed.asset_id);

                                let asset_id = timed.asset_id;
                                let Some(asset_ref) = timed.asset_ref.upgrade() else {
                                    // Asset already dropped elsewhere (no strong refs remain) —
                                    // nothing to expire or evict.
                                    continue;
                                };

                                // 1. Expire the asset and decide whether map-eviction is safe.
                                //    In-flight states are preserved on expire failure.
                                let expire_result = asset_ref
                                    .expire_with_reason(ExpiryReason::Direct {
                                        cause: ExpiryCause::Deadline {
                                            expiration_time: ExpirationTime::At(
                                                timed.expiration,
                                            ),
                                        },
                                    })
                                    .await;
                                let should_evict = match expire_result {
                                    Ok(()) => true,
                                    Err(e) => {
                                        let status = asset_ref.status().await;
                                        let evict_on_failure = matches!(
                                            status,
                                            Status::None
                                                | Status::Directory
                                                | Status::Recipe
                                                | Status::Error
                                                | Status::Cancelled
                                                | Status::Source
                                                | Status::Volatile
                                        );
                                        if !evict_on_failure {
                                            eprintln!(
                                                "Expiration monitor: preserve asset {} after expire failure in {:?}: {}",
                                                asset_id, status, e
                                            );
                                        }
                                        evict_on_failure
                                    }
                                };
                                if !should_evict {
                                    continue;
                                }

                                // 2. Read query and key while holding the data lock briefly.
                                //    Release lock before any async manager operations.
                                let (query, key) = {
                                    let data = asset_ref.data.read().await;
                                    let query = data.query.as_ref().as_ref().cloned();
                                    let key = data.recipe.key().ok().flatten();
                                    (query, key)
                                };

                                // 3. Remove from manager maps (if still occupied by this asset_id).
                                // Teardown: no environment, no maps left to remove it from.
                                let Ok(envref) = asset_ref.try_get_envref().await else {
                                    continue;
                                };
                                let manager = envref.get_asset_manager();
                                let removed = manager
                                    .remove_expired_from_maps(asset_id, query.as_ref(), key.as_ref())
                                    .await;
                                if !removed && (query.is_some() || key.is_some()) {
                                    eprintln!(
                                        "Expiration monitor: could not find matching map entry for expired asset {}",
                                        asset_id
                                    );
                                }
                            } else {
                                break;
                            }
                        }
                    }
                }
            } else {
                // No pending expirations — wait for next message
                match rx.recv().await {
                    Some(ExpirationMonitorMessage::Track {
                        asset_ref,
                        expiration_time,
                    }) => {
                        if let ExpirationTime::At(dt) = expiration_time {
                            let asset_id = asset_ref.id();
                            let should_update = match active_deadline_by_id.get(&asset_id) {
                                Some(existing) => dt < *existing,
                                None => true,
                            };
                            if should_update {
                                active_deadline_by_id.insert(asset_id, dt);
                                heap.push(Reverse(TimedAsset {
                                    expiration: dt,
                                    asset_id,
                                    asset_ref: asset_ref.downgrade(),
                                }));
                            }
                        }
                    }
                    Some(ExpirationMonitorMessage::Untrack { asset_id }) => {
                        active_deadline_by_id.remove(&asset_id);
                    }
                    Some(ExpirationMonitorMessage::Shutdown) | None => {
                        return;
                    }
                }
            }
        }
    }

    /// Allocates the next runtime-unique asset id, as reported by [`AssetRef::id`].
    ///
    /// Ids identify assets *within one process run*; they are not part of an asset's identity —
    /// that is the key (or the query), not this number — so nothing persisted refers to them, and
    /// two runs give the same asset different ids.
    pub fn next_id(&self) -> u64 {
        self.id.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// Get an environment reference.
    ///
    /// # Panics
    ///
    /// When the environment was dropped; the manager holds it weakly. Use
    /// [`Self::try_get_envref`] where the manager may outlive it.
    pub fn get_envref(&self) -> EnvRef<E> {
        expect_envref(&self.envref)
    }

    /// Get an environment reference, or an error once the environment was dropped.
    pub fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        upgrade_envref(&self.envref)
    }

    /// Access the internal dependency manager (pub(crate) — not public API).
    pub(crate) fn dependency_manager(&self) -> &crate::dependencies::DependencyManager<E> {
        &self.dependency_manager
    }

    // NOTE (async-wasm-refactor M-B): version loading is now the shared free helper
    // `crate::assets::load_command_versions_sync(dm, cmr)`, called from `start()`. The
    // `cascade_expire_dependents` / `expire_dependencies_result` / `register_plan_dependencies`
    // methods are now shared default methods on the `AssetManager` trait (Q1). Removed here.

    /// Remove an expired `AssetRef` from the manager's in-memory maps.
    ///
    /// Called by the expiration monitor after `expire()` on the asset.
    /// Only removes the map entry if the stored entry has the same `asset_id`, guarding
    /// against a newer replacement already occupying the same slot.
    ///
    /// # Arguments
    /// - `asset_id`: Unique id of the asset that expired.
    /// - `query`: If the asset is a query-asset, its key into `query_assets`.
    /// - `key`: If the asset is a key-asset, its key into `assets`.
    pub async fn remove_expired_from_maps(
        &self,
        asset_id: u64,
        query: Option<&Query>,
        key: Option<&Key>,
    ) -> bool {
        if let Some(query) = query {
            if self.remove_query_asset_if(query, asset_id).await {
                return true;
            }
        }
        if let Some(key) = key {
            let _mutation = self.key_mutation_lock.lock().await;
            if AssetManager::remove_key_asset_if(self, key, asset_id).await {
                return true;
            }
        }
        // Ad-hoc assets (neither query nor key): no map entry to remove.
        false
    }

    /// Remove `query`'s entry only if it is still the asset `asset_id`.
    ///
    /// The query-map counterpart of [`AssetManager::remove_key_asset_if`]: `remove_if_async`
    /// evaluates the predicate and removes under one bucket lock, so a replacement inserted after
    /// the stale asset was observed is never the entry removed. A `get_async` / compare /
    /// `remove_async` sequence releases the guard in between, and query-slot insertion
    /// (`get_query_asset`) takes no other lock that would close that gap.
    async fn remove_query_asset_if(&self, query: &Query, asset_id: u64) -> bool {
        self.query_assets
            .remove_if_async(query, |asset| asset.id() == asset_id)
            .await
            .is_some()
    }

    /// Track an asset for expiration via the monitor task.
    /// Only `ExpirationTime::At(_)` entries are tracked; Never/Immediately are ignored.
    pub(crate) fn track_expiration(
        &self,
        asset_ref: &AssetRef<E>,
        expiration_time: &ExpirationTime,
    ) {
        if let ExpirationTime::At(_) = expiration_time {
            let _ = self.monitor_tx.send(ExpirationMonitorMessage::Track {
                asset_ref: asset_ref.clone(),
                expiration_time: expiration_time.clone(),
            });
        }
        // Never / Immediately: not tracked (Immediately assets never reach Ready status)
    }

    /// Cancel any pending expiration tracking for the asset with the given id.
    pub fn untrack_expiration(&self, asset_id: u64) {
        let _ = self
            .monitor_tx
            .send(ExpirationMonitorMessage::Untrack { asset_id });
    }

    /// Constructs and initializes a new asset from a recipe.
    /// Asset is not tracked by the asset manager.
    /// Arguments:
    /// - `recipe`: Recipe describing how the asset should be resolved/evaluated.
    pub fn create_asset(&self, recipe: Recipe) -> AssetRef<E> {
        let asset = AssetRef::new_from_recipe(self.next_id(), recipe, None, self.get_envref());
        asset
    }

    /// Constructs and initializes a new dummy asset
    /// A dummy asset is an asset created from an empty recipe
    pub fn create_dummy_asset(&self) -> AssetRef<E> {
        let recipe = Query::new().into();
        let asset = AssetRef::new_from_recipe(self.next_id(), recipe, None, self.get_envref());
        asset
    }

    /// Convinience method to get a recipe provider from the environment reference.
    /// Used e.g. by: `contains`, `evaluate_recipe`, `get_asset_info`
    pub fn get_recipe_provider(&self) -> Arc<dyn AsyncRecipeProvider<E>> {
        self.get_envref().get_recipe_provider()
    }

    /// Builds the ad-hoc key recipe a fresh resource asset is constructed with, carrying the
    /// `stored`/`cached` flags resolved from the key's real recipe by [`Self::get_resource_asset`].
    ///
    /// The asset's authoritative recipe is still adopted later, in `evaluate` — this only makes
    /// sure nothing between construction and that point can persist the asset without the flags
    /// already recorded in its metadata (`Recipe::get_asset_info` copies them through).
    fn ad_hoc_resource_recipe(
        key: &Key,
        stored: Option<bool>,
        cached: Option<CacheStrategy>,
    ) -> Recipe {
        let mut recipe: Recipe = key.into();
        recipe.stored = stored;
        recipe.cached = cached;
        recipe
    }

    /// Returns a resource asset assuming it is non-volatile and cached (registered for reuse).
    /// Used by: `get_resource_asset` in this module.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    /// - `stored` / `cached`: Flags resolved from the key's recipe by the caller.
    async fn get_nonvolatile_resource_asset(
        &self,
        key: &Key,
        stored: Option<bool>,
        cached: Option<CacheStrategy>,
    ) -> Result<AssetRef<E>, Error> {
        eprintln!("Getting non-volatile asset for key {}", key);

        // Cache construction races with replacement/removal operations. Once a cache miss is
        // observed, claim the mutation gate and re-check through `entry_async` before creating
        // the recipe asset.
        let envref = self.try_get_envref()?;
        let _mutation = self.key_mutation_lock.lock().await;

        let entry = self
            .assets
            .entry_async(key.clone())
            .await
            .or_insert_with(|| {
                AssetRef::<E>::new_from_recipe(
                    self.next_id(),
                    Self::ad_hoc_resource_recipe(key, stored, cached),
                    Some(key.clone()),
                    envref,
                )
            });

        Ok(entry.get().clone())
    }

    /// Returns a resource asset that is `cached: false` — a fresh, unregistered asset per
    /// request, modeled on [`Self::get_volatile_resource_asset`] but **not** marked volatile.
    /// Used by: `get_resource_asset` in this module.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    /// - `stored` / `cached`: Flags resolved from the key's recipe by the caller.
    async fn get_uncached_resource_asset(
        &self,
        key: &Key,
        stored: Option<bool>,
        cached: Option<CacheStrategy>,
    ) -> Result<AssetRef<E>, Error> {
        eprintln!("Getting uncached asset for key {}", key);
        let asset = AssetRef::new_from_recipe(
            self.next_id(),
            Self::ad_hoc_resource_recipe(key, stored, cached),
            Some(key.clone()),
            self.try_get_envref()?,
        );
        let strategy = cached.unwrap_or(self.recipe_cache_strategy());
        mark_unregistered(
            &asset,
            &format!("Not cached for reuse: the recipe cache strategy '{strategy}' keeps no result"),
        )
        .await;
        Ok(asset)
    }

    /// Returns resource asset assuming it is volatile
    /// Used by: `get_resource_asset` in this module.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    /// - `stored` / `cached`: Flags resolved from the key's recipe by the caller. Neither flag
    ///   makes an asset volatile — volatility is decided independently, before this is called.
    async fn get_volatile_resource_asset(
        &self,
        key: &Key,
        stored: Option<bool>,
        cached: Option<CacheStrategy>,
    ) -> Result<AssetRef<E>, Error> {
        eprintln!("Getting volatile asset for key {}", key);
        let asset_ref = AssetRef::new_from_recipe(
            self.next_id(),
            Self::ad_hoc_resource_recipe(key, stored, cached),
            Some(key.clone()),
            self.try_get_envref()?,
        );

        // Set is_volatile flag in AssetData and Metadata
        {
            let mut data = asset_ref.data.write().await;
            data.is_volatile = true;
            if let Metadata::MetadataRecord(ref mut mr) = data.metadata {
                mr.is_volatile = true;
            }
        }

        Ok(asset_ref)
    }

    /// Returns a resource asset.
    ///
    /// Resolves the key's recipe once — through `recipe_opt`, as `is_volatile` already did
    /// internally — and carries its `stored`/`cached` flags into whichever constructor builds
    /// the asset, so they are recorded in the asset's metadata before anything can persist it.
    /// This does **not** run in `resolve_volatility_before_evaluation`: that step runs before
    /// the recipe provider's recipe replaces the ad-hoc key recipe, so the flags read there
    /// would always be `None`.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    async fn get_resource_asset(&self, key: &Key) -> Result<AssetRef<E>, Error> {
        let recipe = self.recipe_opt(key).await?;
        let is_volatile = match &recipe {
            Some(recipe) => recipe.is_volatile(self.try_get_envref()?).await?,
            None => false,
        };
        let (stored, cached) = match &recipe {
            Some(recipe) => (recipe.stored, recipe.cached),
            None => (None, None),
        };
        // The recipe strategy governs a recipe evaluation: a key with no recipe (plain data) is
        // kept as before.
        let keeps_result = match &recipe {
            Some(recipe) => recipe
                .effective_cache_strategy(self.recipe_cache_strategy())
                .keeps_result(),
            None => true,
        };
        if is_volatile {
            self.get_volatile_resource_asset(key, stored, cached).await
        } else if !keeps_result {
            // An asset that already exists — a value installed by `set_state`, say — is reused
            // under every strategy; only a new one goes unregistered.
            if let Some(existing) = self.lookup_key_asset(key) {
                return Ok(existing);
            }
            self.get_uncached_resource_asset(key, stored, cached).await
        } else {
            self.get_nonvolatile_resource_asset(key, stored, cached)
                .await
        }
    }

    /// Returns a query asset assuming it is non-volatile
    /// Used by: `get_query_asset` in this module.
    ///
    /// Arguments:
    /// - `query`: Query used to create an asset
    async fn get_nonvolatile_query_asset(
        &self,
        query: &Query,
        recipe: Recipe,
    ) -> Result<AssetRef<E>, Error> {
        eprintln!("Getting non-volatile asset for query {}", query);

        let envref = self.try_get_envref()?;
        let entry = self
            .query_assets
            .entry_async(query.clone())
            .await
            .or_insert_with(|| AssetRef::<E>::new_from_recipe(self.next_id(), recipe, None, envref));

        Ok(entry.get().clone())
    }

    /// Returns a query asset assuming it is volatile
    /// Used by: `get_query_asset` in this module.
    ///
    /// Arguments:
    /// - `query`: Query used to create an asset
    async fn get_volatile_query_asset(&self, query: &Query) -> Result<AssetRef<E>, Error> {
        eprintln!("Getting volatile asset for query {}", query);
        let asset_ref = AssetRef::new_from_recipe(self.next_id(), query.into(), None, self.try_get_envref()?);

        // Set is_volatile flag in AssetData and Metadata
        {
            let mut data = asset_ref.data.write().await;
            data.is_volatile = true;
            if let Metadata::MetadataRecord(ref mut mr) = data.metadata {
                mr.is_volatile = true;
            }
        }

        Ok(asset_ref)
    }

    /// Returns a query asset
    /// Used by: `get_asset` in this module.
    ///
    /// Arguments:
    /// - `query`: Query used to create an asset
    async fn get_query_asset(&self, query: &Query) -> Result<AssetRef<E>, Error> {
        self.get_query_asset_for(query, QueryAssetOrigin::TopLevel).await
    }

    /// Returns a query asset for `origin` (`specs/design/plan-policy/`).
    ///
    /// The query's plan is built once and read for both volatility and the last command's
    /// `cached` declaration. A volatile query gets a fresh volatile asset; otherwise
    /// [`QueryRetention`] decides whether a new asset is registered. An unregistered one is still
    /// served from the map when it is already there — an intermediate that exists is reused by
    /// everyone.
    async fn get_query_asset_for(
        &self,
        query: &Query,
        origin: QueryAssetOrigin,
    ) -> Result<AssetRef<E>, Error> {
        let plan = crate::interpreter::make_plan(self.try_get_envref()?, query.clone()).await?;
        if plan.is_volatile {
            return self.get_volatile_query_asset(query).await;
        }
        let retention = QueryRetention::decide(origin, self.query_cache_strategy(), &plan);
        if retention.registers() {
            return self.get_nonvolatile_query_asset(query, retention.recipe(query)).await;
        }
        if let Some(existing) = self.query_assets.read_async(query, |_, v| v.clone()).await {
            return Ok(existing);
        }
        Ok(retention
            .unregistered(self.next_id(), query, self.try_get_envref()?)
            .await)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> Drop for DefaultAssetManager<E> {
    fn drop(&mut self) {
        // Stop both background tasks. Both calls are synchronous and lock-free (an unbounded
        // send; an atomic and a notify), so this is safe wherever the environment is dropped —
        // including inside the job-queue task itself, when it releases the last pin.
        self.job_queue.shutdown();
        let _ = self.monitor_tx.send(ExpirationMonitorMessage::Shutdown);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[async_trait]
impl<E: Environment> AssetManager<E> for DefaultAssetManager<E> {
    fn dependency_audit_policy(&self) -> DependencyAuditPolicy {
        self.dependency_audit
    }
    fn version_verification(&self) -> VersionVerification {
        self.verify_versions
    }
    fn external_change_policy(&self) -> ExternalChangePolicy {
        self.external_change
    }
    fn recipe_cache_strategy(&self) -> CacheStrategy {
        self.recipe_cache_strategy
    }
    fn query_cache_strategy(&self) -> CacheStrategy {
        self.query_cache_strategy
    }
    fn cut_predecessors(&self) -> bool {
        self.cut_predecessors
    }
    fn stale_run_cancel_window(&self) -> std::time::Duration {
        self.stale_run_cancel_window
    }
    fn detached_runs(&self) -> Option<&DetachedRuns<E>> {
        Some(&self.detached_runs)
    }
    async fn owned_key_asset(&self, key: &Key) -> Option<AssetRef<E>> {
        let asset = self.lookup_key_asset(key)?;
        if !asset.is_volatile().await {
            return Some(asset);
        }
        let _mutation = self.key_mutation_lock.lock().await;
        self.remove_key_asset_if(key, asset.id()).await;
        None
    }

    async fn to_override(&self, key: &Key) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        if let Some(asset_ref) = self.lookup_key_asset(key) {
            asset_ref.to_override().await?;
            match asset_ref.persistence_status().await {
                PersistenceStatus::Persisted => {
                    let metadata = asset_ref.get_metadata().await?;
                    self.try_get_envref()?
                        .get_async_store()
                        .set_metadata(key, &metadata)
                        .await?;
                }
                PersistenceStatus::NonSerializable => {}
                PersistenceStatus::NotPersisted | PersistenceStatus::None => {
                    asset_ref.persist_with_status_tracking(false).await;
                }
            }
            // The mutation gate keeps a concurrent eviction or replacement from removing this
            // entry while its durable state is being promoted; do not reinsert a stale ref.
            return Ok(());
        }
        let store = self.try_get_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Err(Error::key_not_found(key));
        }
        let (_binary, mut metadata) = store.get(key).await?;
        if !metadata.status().has_data() {
            return Err(Error::key_not_found(key));
        }
        if metadata.status() == Status::Source {
            // A user value is already authoritative; as `AssetRef::to_override`, a no-op.
            return Ok(());
        }
        metadata.set_status(Status::Override)?;
        store.set_metadata(key, &metadata).await?;
        Ok(())
    }

    /// Returns an asset evaluating the query
    /// Asset is either cached of scheduled for execution.
    /// If asset contains a value, it can be considered to have a valid (ready or volatile, not expired) value.
    /// Due to timing issues it may happen that it accidentaly expires before it can be used,
    /// so it is good to check the expiration before use.
    /// Once an asset is expired, a new get_asset request is needed.
    ///
    /// Arguments:
    /// - `query`: Query used to create an asset
    async fn get_asset(&self, query: &Query) -> Result<AssetRef<E>, Error> {
        if let Some(key) = query.key() {
            self.get(&key).await
        } else {
            loop {
                let assetref = self.get_query_asset(query).await?;
                let status = assetref.status().await;
                // Stale-terminal states are a cache miss: Expired, Error and Cancelled are all
                // re-evaluated on a fresh manager request (a failure may be transient). Volatile
                // joins them for a different reason — a volatile asset is used once and never
                // reused, so it must not be served from the map even though it is finished.
                // Dropping the entry rebuilds a fresh Recipe asset next iteration (no infinite
                // loop, since a stored Error/Cancelled is not fast-tracked, and a volatile asset
                // is never inserted in the first place).
                if matches!(
                    status,
                    Status::Expired | Status::Error | Status::Cancelled | Status::Volatile
                ) {
                    self.remove_query_asset_if(query, assetref.id()).await;
                    continue;
                }
                if status.is_finished() {
                    return Ok(assetref);
                }
                if assetref.fast_track().await? {
                    return Ok(assetref.clone());
                }

                self.job_queue.submit(assetref.clone()).await?;
                return Ok(assetref);
            }
        }
    }

    async fn get_dependency_asset(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
    ) -> Result<AssetRef<E>, Error> {
        loop {
            // Resolve the AssetRef WITHOUT global submission (captured exactly once).
            let asset = if let Some(key) = query.key() {
                self.get_resource_asset(&key).await?
            } else {
                // A non-keyed dependency is created under its creator's strategy.
                let creator = parent.cache_strategy().await;
                self.get_query_asset_for(query, QueryAssetOrigin::Dependency(creator))
                    .await?
            };
            // Stale-terminal at SCHEDULING time: evict and recompute. Expired, Error and
            // Cancelled are all treated as a cache miss (a failure may be transient), and Volatile
            // because a volatile asset is never reused, mirroring
            // the stale-terminal eviction in `get`/`get_asset` so a dependency request rebuilds
            // exactly like a top-level one. This is the ONLY point where such a dependency is
            // refreshed — once the dependent is executing, `wait_for_dependency` uses the stale
            // value (Expired) or fails the parent (a *fresh* Error/Cancelled produced during this
            // evaluation), with no mid-run recompute. A freshly resolved asset starts in a
            // pre-execution state, so this cannot spin.
            if matches!(
                asset.status().await,
                Status::Expired | Status::Error | Status::Cancelled | Status::Volatile | Status::Directory
            ) {
                match query.key() {
                    Some(key) => {
                        self.remove_expired_from_maps(asset.id(), None, Some(&key))
                            .await;
                    }
                    None => {
                        self.remove_expired_from_maps(asset.id(), Some(query), None)
                            .await;
                    }
                }
                continue;
            }
            // Already data-bearing or finished — nothing to schedule.
            if asset.poll_state().await.is_some() || asset.status().await.is_finished() {
                return Ok(asset);
            }
            // Fast-track from the store if the value is already persisted.
            let fast_tracked = asset.fast_track().await?;
            if fast_tracked {
                return Ok(asset);
            }
            // The dependency belongs to its parent's evaluation session, so its own upstream
            // resolves in the same session. Adopted before it can start.
            if let Some(session) = parent.evaluation_session().await {
                asset.adopt_evaluation_session(&session).await;
            }
            // Schedule: start now if capacity allows, else enqueue on the parent's LOCAL queue
            // (Status::Submitted here means "queued on a local queue", not the global jobs list).
            if !self.job_queue.try_to_start_immediately(&asset).await? {
                asset.submitted().await?;
                self.job_queue
                    .push_local_dependency(parent.id(), &asset)
                    .await;
            }
            return Ok(asset);
        }
    }

    async fn get_dependency_asset_with_payload(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
        payload: Option<E::Payload>,
        payload_path: Vec<Query>,
    ) -> Result<AssetRef<E>, Error> {
        let _ = parent;
        // A payload-requiring query is volatile by construction, so `get_query_asset`
        // resolves it to a fresh, unshared asset that is in no map and cannot be reused.
        // There is nothing to fast-track and nothing to evict; run it inline in the
        // caller's future rather than consuming a job-queue slot.
        // Keys are a payload boundary: a payload is per-call caller context and is deliberately
        // not part of an asset's identity, so it cannot reach a keyed asset. Resolving a key here
        // would hand back the *map-registered* asset and then run it with a payload, leaving a
        // payload-evaluated value in the key map for the next caller to receive without one.
        // Unreachable at HEAD — a pure key query reports `PayloadRequirement::None` — so this
        // names the boundary rather than serving a case.
        if query.key().is_some() {
            return Err(Error::general_error(format!(
                "Query '{}' is a key and cannot be evaluated with a payload: a payload does not \
                 cross a key boundary, so a keyed asset would become unreusable while remaining \
                 in the key map.",
                query.encode()
            ))
            .with_query(query));
        }
        let asset = self.get_query_asset(query).await?;
        asset.set_payload_path(payload_path).await;
        asset.run(payload).await?;
        Ok(asset)
    }

    async fn drain_dependencies(&self, parent: &AssetRef<E>) -> Result<(), Error> {
        let parent_id = parent.id();
        let mut entered = false;
        while let Some(dep) = self.job_queue.pop_local_dependency(parent_id).await {
            if dep.poll_state().await.is_some() || dep.status().await.is_finished() {
                continue;
            }
            match dep.try_claim_for_run(&self.job_queue).await? {
                Some(claim) => {
                    parent.enter_dependencies(&dep).await?;
                    entered = true;
                    // In a task of its own, so the stack does not grow with the chain.
                    self.run_claimed_in_own_task(dep, claim).await;
                }
                None => {
                    // Running or finished elsewhere — skip.
                }
            }
        }
        if entered {
            parent.leave_dependencies_and_resume().await?;
        }
        Ok(())
    }

    async fn wait_for_dependency(
        &self,
        parent: &AssetRef<E>,
        dependency: &AssetRef<E>,
    ) -> Result<State<E::Value>, Error> {
        loop {
            // Authoritative status first: poll_state fabricates a none-valued state for
            // Error/Cancelled, so those MUST be handled before polling.
            let status = dependency.status().await;
            match status {
                Status::Cancelled => {
                    // Cascade: the dependent is cancelled too, unless its command handles the
                    // error. The run decides its status (D1); the wait only reports.
                    let e = parent.cancelled_dependency_cause(dependency).await;
                    let _ = parent.leave_dependencies_and_resume().await;
                    return Err(e);
                }
                Status::Error => {
                    // Carry the dependency's own error up, rather than replacing it with the fact
                    // that a dependency failed. Which asset failed is the least useful half of the
                    // story, and it is the only half a caller sees once an evaluation boundary
                    // sits between them and the command that actually failed.
                    let e = match dependency.stored_error().await {
                        // Surface the cause as it stands. Rebuilding it through `from_error` would
                        // store the cause's *rendered* form — which already carries its command
                        // name and position — and then re-attach both, so the message would read
                        // "Command 'x' failed: Command 'x' failed: ... at .. at ..".
                        Some(cause) => cause,
                        // Named by key or query, which mean something once persisted in the
                        // dependent's metadata; the runtime id does not.
                        None => Error::general_error(format!(
                            "Dependency {} did not produce a value (status {:?})",
                            dependency.expiry_subject().await,
                            status
                        )),
                    };
                    // The run decides the dependent's status (D1): an unhandled error fails it
                    // with this same cause, a handled one lets it finish.
                    let _ = parent.leave_dependencies_and_resume().await;
                    return Err(e);
                }
                Status::Ready
                | Status::Source
                | Status::Override
                | Status::Volatile
                | Status::Directory => {
                    if let Some(state) = dependency.poll_state().await {
                        let _ = parent.leave_dependencies_and_resume().await;
                        return Ok(state);
                    }
                }
                Status::Expired => {
                    // Execution-time expiry: this dependent's evaluation has already started,
                    // so we do NOT recompute the dependency (that risks unbounded re-execution
                    // when its freshness window is shorter than this asset's evaluation time —
                    // scheduling-time refresh happens only in `get_dependency_asset`).
                    match dependency.poll_state_any_status().await {
                        // Stale value still present: use it and propagate staleness — this
                        // dependent is labeled expired at completion (see finish_run_with_result).
                        Some(state) => {
                            parent.note_expired_dependency(dependency).await?;
                            let _ = parent.leave_dependencies_and_resume().await;
                            return Ok(state);
                        }
                        // Expired AND evicted: the input is gone and cannot be reproduced
                        // here — fail the dependent's evaluation.
                        None => {
                            let e = Error::general_error(format!(
                                "Dependency {} expired and was evicted before its value could \
                                 be used",
                                dependency.expiry_subject().await
                            ));
                            let _ = parent.leave_dependencies_and_resume().await;
                            return Err(e);
                        }
                    }
                }
                Status::None
                | Status::Recipe
                | Status::Submitted
                | Status::Dependencies
                | Status::Processing
                | Status::Partial
                | Status::Storing => {}
            }

            // Guarantee progress: drain our own local queue (may inline-run the dependency).
            self.drain_dependencies(parent).await?;
            if dependency.poll_state().await.is_some() {
                // Resolved (data-bearing) or now Error/Cancelled — let the loop top decide.
                continue;
            }

            // Not on our queue and not yet resolved: claim it directly (recovers deps
            // re-parked by a cancelled holder or globally submitted), else subscribe & wait.
            match dependency.try_claim_for_run(&self.job_queue).await? {
                Some(claim) => {
                    parent.enter_dependencies(dependency).await?;
                    self.run_claimed_in_own_task(dependency.clone(), claim).await;
                }
                None => {
                    parent.enter_dependencies(dependency).await?;
                    let mut rx = dependency.subscribe_to_notifications().await;
                    // Close the lost-wakeup race: the dependency may have resolved between
                    // the claim attempt above and this subscribe, in which case its
                    // ValueProduced/JobFinished notification already fired and `changed()`
                    // would block forever. The resolving write (`set_state`/`set_value`)
                    // stores the value under the same `data.write()` lock it then sends the
                    // notification from, so if we still observe no resolution here, a future
                    // notification is guaranteed to arrive. Re-poll before awaiting; the loop
                    // top re-evaluates once we return, so no extra notification is needed.
                    if dependency.poll_state().await.is_none()
                        && !dependency.status().await.is_finished()
                    {
                        let _ = rx.changed().await;
                    }
                }
            }
        }
    }

    /// Create an ad-hoc asset applied to a state, and evaluate it before returning.
    ///
    /// Ad hoc means: in no map, never reused, not a keyed asset, never written to the store. It
    /// therefore runs inline in the caller's future rather than taking a job-queue slot.
    async fn apply(
        &self,
        recipe: Recipe,
        initial_state: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        let asset_ref =
            AssetData::new_ext(self.next_id(), recipe, initial_state, None, self.try_get_envref()?)
                .to_ref();
        asset_ref.run(payload).await?;
        Ok(asset_ref)
    }

    /// As [`Self::apply`], inside `parent`'s evaluation session.
    async fn apply_for(
        &self,
        parent: &AssetRef<E>,
        recipe: Recipe,
        initial_state: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        let asset_ref =
            AssetData::new_ext(self.next_id(), recipe, initial_state, None, self.try_get_envref()?)
                .to_ref();
        if let Some(session) = parent.evaluation_session().await {
            asset_ref.adopt_evaluation_session(&session).await;
        }
        // A failure is recorded in the asset (see the trait method).
        let _ = asset_ref.run(payload).await;
        Ok(asset_ref)
    }

    /// Queue an ad-hoc asset and return it at once (see the trait method).
    async fn apply_queued(
        &self,
        recipe: Recipe,
        initial_state: State<E::Value>,
    ) -> Result<AssetRef<E>, Error> {
        let asset_ref =
            AssetData::new_ext(self.next_id(), recipe, initial_state, None, self.try_get_envref()?)
                .to_ref();
        self.job_queue.submit(asset_ref.clone()).await?;
        Ok(asset_ref)
    }

    /// Get resource asset
    async fn get(&self, key: &Key) -> Result<AssetRef<E>, Error> {
        loop {
            eprintln!("Getting asset for key {}", key);
            let asset_ref = self.get_resource_asset(key).await?;
            let status = asset_ref.status().await;
            // Stale-terminal states are a cache miss: Expired, Error and Cancelled are all
            // re-evaluated on a fresh manager request (a failure may be transient). Volatile joins
            // them for a different reason — a volatile asset is used once and never reused, so it
            // must not be served from the map even though it is finished. Dropping the entry
            // rebuilds a fresh Recipe asset next iteration (no infinite loop, since a stored
            // Error/Cancelled is not fast-tracked, and a volatile asset is never inserted in the
            // first place).
            //
            // Note this is the check on *entry*: an asset that turns out volatile during this
            // call is still returned to the caller below. Used once, then evicted.
            if matches!(
                status,
                Status::Expired | Status::Error | Status::Cancelled | Status::Volatile | Status::Directory
            ) {
                let _mutation = self.key_mutation_lock.lock().await;
                AssetManager::remove_key_asset_if(self, key, asset_ref.id()).await;
                continue;
            }
            if status.is_finished() {
                return Ok(asset_ref);
            }
            eprintln!("Trying fast track for asset with key {}", key);
            if asset_ref.fast_track().await? {
                eprintln!("Fast track successful for asset with key {}", key);
                return Ok(asset_ref);
            }
            eprintln!("Submitting asset with key {} to job queue", key);
            self.job_queue.submit(asset_ref.clone()).await?;

            return Ok(asset_ref);
        }
    }

    /// Set binary value ot the asset
    /// Equivalent of store set method.
    /// For assets with recipes, this can be considered an Override, and the status is set accordingly.
    /// For assets without a recipe this simply creates a Source value and persists the data in store.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    /// - `binary`: Serialized bytes to persist for key-based set operations.
    /// - `metadata`: Metadata payload to read/update/persist for this operation.
    async fn set_binary(
        &self,
        key: &Key,
        binary: &[u8],
        mut metadata: MetadataRecord,
    ) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        cancel_detached_run(self, key).await;

        let mut replaced: Option<AssetRef<E>> = None;
        // Adds non-fatal metadata consistency warnings for externally supplied values.
        // 1. Cancel any existing processing asset for this key
        if self.assets.contains_async(key).await {
            if let Some(asset_entry) = self.assets.get_async(key).await {
                let asset_ref = asset_entry.get().clone();
                drop(asset_entry);

                // Cancel if processing
                asset_ref.cancel_for_replacement().await?;
                replaced = Some(asset_ref.clone());
                // Cancel any pending expiration tracking for this asset
                self.untrack_expiration(asset_ref.id());
            }

            // Remove from assets map (set() is store-only, no AssetRef created)
            let _ = self.assets.remove_async(key).await;
        }
        let result = async {
            // 2. Determine status based on input status and recipe existence
            let input_status = metadata.status;
            let final_status = match written_status(input_status) {
                Some(status) => status,
                None => written_status_with_recipe(
                    recipe_recomputes(
                        self.get_recipe_provider().as_ref(),
                        key,
                        self.try_get_envref()?,
                    )
                    .await?,
                ),
            };
            metadata.status = final_status;
            validate_required_metadata_fields(key, &metadata, self.try_get_envref()?.get_type_registry())?;
            add_soft_consistency_warnings(&mut metadata);

            // 3. Update timestamp and add log entry
            metadata.set_updated_now();
            metadata.add_log_entry(LogEntry::info("Data set externally".to_string()));
            if final_status == Status::Expired {
                log_supplied_expiry_record(&mut metadata, key, "set_binary");
            }

            // 4. Compute version from binary content and store in metadata
            let dep_key = crate::metadata::DependencyKey::from(key);
            if final_status != Status::Volatile && final_status != Status::Error {
                let version = crate::metadata::Version::from_content(binary);
                metadata.version = Some(version);
            }

            // 5. Handle Error status specially - store empty binary with metadata
            // `stored: false` on the supplied metadata (true unless the caller set it) skips this
            // write entirely — an explicit set is still allowed to bypass a `stored: false` recipe by
            // supplying `stored: true` in its own metadata, which is why the flag read here is the
            // *supplied* one, not the recipe's.
            let store = self.try_get_envref()?.get_async_store();
            if metadata.stored() {
                if final_status == Status::Error {
                    // Store empty binary with error metadata
                    store.set(key, &[], &metadata.clone().into()).await?;
                } else {
                    // Store binary and metadata
                    store
                        .set(key, binary, &metadata.clone().into())
                        .await
                        .map_err(|e| {
                            // On failure, try to clean up (best effort)
                            // Note: We can't do async cleanup in map_err, so just return the error
                            e
                        })?;
                }
            }

            // 6. Register version and cascade expire dependents (non-volatile only)
            if matches!(
                final_status,
                Status::Ready | Status::Source | Status::Override
            ) {
                if let Some(version) = metadata.version {
                    self.publish_version(&dep_key, version).await;
                }
            }

            Ok(())
        }
        .await;
        if let Some(asset) = &replaced {
            // The replaced asset's last message, once the key holds its new value.
            asset.notify_removed().await;
        }
        if result.is_ok() {
            // Outside `key_mutation_lock`: two concurrent writes into one directory may each
            // list and register, and the last listing is the true current membership.
            drop(_mutation);
            self.refresh_listing_version(&key.parent()).await;
        }
        result
    }

    /// Set the state of the asset
    /// For assets with recipes, this can be considered an Override, and the status is set accordingly.
    /// For assers without a recipe this simply creates a Source value and persists the data in store.
    ///
    /// Arguments:
    /// - `key`: Store key identifying the target asset/resource.
    /// - `state`: State value (data + metadata) to persist for key-based set_state operations.
    async fn set_state(&self, key: &Key, state: State<E::Value>) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        cancel_detached_run(self, key).await;

        let mut replaced: Option<AssetRef<E>> = None;
        // Adds non-fatal metadata consistency warnings for externally supplied state.
        // 1. Cancel any existing processing asset for this key
        if self.assets.contains_async(key).await {
            if let Some(asset_entry) = self.assets.get_async(key).await {
                let asset_ref = asset_entry.get().clone();
                drop(asset_entry);

                // Cancel if processing
                asset_ref.cancel_for_replacement().await?;
                replaced = Some(asset_ref.clone());
                // Cancel any pending expiration tracking for this asset
                self.untrack_expiration(asset_ref.id());
            }

            // Remove from assets map
            let _ = self.assets.remove_async(key).await;
        }
        let result = async {
            // 2. Determine status based on input status and recipe existence
            let input_status = state.metadata.status();
            let final_status = match written_status(input_status) {
                Some(status) => status,
                None => written_status_with_recipe(
                    recipe_recomputes(
                        self.get_recipe_provider().as_ref(),
                        key,
                        self.try_get_envref()?,
                    )
                    .await?,
                ),
            };

            // 3. Create metadata record with updated status, timestamp, and log entry
            let mut metadata = state.metadata.as_ref().clone();
            metadata.set_status(final_status)?;
            validate_required_metadata_fields_enum(
                key,
                &metadata,
                self.try_get_envref()?.get_type_registry(),
            )?;
            add_soft_consistency_warnings_enum(&mut metadata)?;
            metadata.set_updated_now()?;
            metadata.add_log_entry(LogEntry::info("State set externally".to_string()))?;
            if final_status == Status::Expired {
                log_supplied_expiry(&mut metadata, key, "set_state");
            }

            // 4. Compute version for non-volatile states
            let dep_key = crate::metadata::DependencyKey::from(key);
            if final_status != Status::Volatile && final_status != Status::Error {
                let version = match state.as_bytes() {
                    Ok(binary) => crate::metadata::Version::from_content(&binary),
                    // `new_unique`, not `from_time_now`: what is needed here is a *distinct* version
                    // per set, and a bare timestamp can repeat within one clock tick.
                    Err(_) => crate::metadata::Version::new_unique(),
                };
                metadata.set_version(Some(version))?;
            }

            // 5. Create new AssetRef with the state
            let recipe: Recipe = key.into();
            let mut asset_data = AssetData::new_ext(
                self.next_id(),
                recipe,
                State::new(), // Empty initial state
                Some(key.clone()),
                self.try_get_envref()?,
            );
            asset_data.data = Some(Arc::new(state.data_unchecked().as_ref().clone()));
            asset_data.metadata = metadata.clone();
            asset_data.status = final_status;
            asset_data.binary = None; // Clear binary, we have the data

            let asset_ref = asset_data.to_ref();

            // 6. Store in assets map
            assert!(self.try_insert_key_asset(key, asset_ref.clone()).await);

            // 7. Handle Error status specially - store empty binary with metadata
            // `stored: false` on the supplied metadata (true unless the caller set it) skips this
            // write entirely — see `set_binary` above for the same read of the *supplied* metadata.
            let store = self.try_get_envref()?.get_async_store();
            if metadata.stored() {
                if final_status == Status::Error {
                    // Store empty binary with error metadata
                    store.set(key, &[], &metadata.clone().into()).await?;
                } else {
                    // 8. Try to serialize and store (handle non-serializable gracefully)
                    match state.as_bytes() {
                        Ok(binary) => {
                            store.set(key, &binary, &metadata.clone().into()).await?;
                        }
                        Err(_) => {
                            // Non-serializable data - store metadata only
                            store.set_metadata(key, &metadata.clone().into()).await?;
                        }
                    }
                }
            }

            // 9. Register version and cascade expire dependents (non-volatile only)
            if matches!(
                final_status,
                Status::Ready | Status::Source | Status::Override
            ) {
                let version = metadata.version().unwrap_or(Version::unknown());
                if let Some(version) = metadata.version() {
                    self.publish_version(&dep_key, version).await;
                }
                // Track the asset in the dependency manager, replacing the key's incoming edges
                let expired = self.dependency_manager.track_replacing_asset(&asset_ref).await;
                self.expire_dependencies_result(expired, ExpiryCause::Updated { version })
                    .await;
            }

            Ok(())
        }
        .await;
        if let Some(asset) = &replaced {
            // The replaced asset's last message, once the key holds its new value.
            asset.notify_removed().await;
        }
        if result.is_ok() {
            // Outside `key_mutation_lock`: two concurrent writes into one directory may each
            // list and register, and the last listing is the true current membership.
            drop(_mutation);
            self.refresh_listing_version(&key.parent()).await;
        }
        result
    }

    // --- manager-primitive methods (delegate to inherent bodies / provide new ones) ---

    fn eval_mode(&self) -> EvalMode {
        EvalMode::Queued
    }

    fn lookup_key_asset(&self, key: &Key) -> Option<AssetRef<E>> {
        self.assets.read_sync(key, |_k, v| v.clone())
    }

    fn lookup_query_asset(&self, query: &Query) -> Option<AssetRef<E>> {
        match query.key() {
            Some(key) => self.lookup_key_asset(&key),
            None => self.query_assets.read_sync(query, |_q, v| v.clone()),
        }
    }

    async fn remove_key_asset(&self, key: &Key) {
        let _ = self.assets.remove_async(key).await;
    }

    async fn remove_key_asset_if(&self, key: &Key, asset_id: u64) -> bool {
        // `remove_if_async` evaluates the predicate and removes under one bucket lock. A
        // `get_async` / compare / `remove_async` sequence would release the entry guard in
        // between, and a replacement registered in that gap would be the thing removed —
        // exactly the race the id check exists to prevent.
        self.assets
            .remove_if_async(key, |asset| asset.id() == asset_id)
            .await
            .is_some()
    }

    fn next_id_for_asset(&self) -> u64 {
        self.next_id()
    }

    fn get_envref(&self) -> EnvRef<E> {
        DefaultAssetManager::get_envref(self)
    }

    fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        DefaultAssetManager::try_get_envref(self)
    }

    fn untrack_expiration(&self, asset_id: u64) {
        DefaultAssetManager::untrack_expiration(self, asset_id);
    }

    fn create_temporary_asset(&self) -> AssetRef<E> {
        AssetRef::new_temporary(self.get_envref())
    }

    fn start(&self) -> Result<(), Error> {
        let envref = self.try_get_envref()?;
        let cmr = envref.get_command_metadata_registry();
        // At first startup nothing can have changed, so the reported list is empty. Re-running
        // `start` is harmless for the same reason; a caller wanting the cascade uses
        // `refresh_command_versions_and_expire`.
        let _changed = load_command_versions_sync(&self.dependency_manager, cmr);
        self.started
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn is_started(&self) -> bool {
        self.started.load(std::sync::atomic::Ordering::Acquire)
    }

    fn track_expiration(&self, asset_ref: &AssetRef<E>, expiration_time: &ExpirationTime) {
        DefaultAssetManager::track_expiration(self, asset_ref, expiration_time);
    }

    async fn remove_expired_from_maps(
        &self,
        asset_id: u64,
        query: Option<&Query>,
        key: Option<&Key>,
    ) -> bool {
        DefaultAssetManager::remove_expired_from_maps(self, asset_id, query, key).await
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> DependencyManagerAccess<E> for DefaultAssetManager<E> {
    fn dependency_manager(&self) -> &crate::dependencies::DependencyManager<E> {
        DefaultAssetManager::dependency_manager(self)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment> KeyMutationAccess for DefaultAssetManager<E> {
    fn key_mutation_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.key_mutation_lock
    }
}

/// The text of a panic payload: the `&str` or `String` a `panic!` carries, else a placeholder.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a non-text panic payload".to_string()
    }
}

/// Native bounded-concurrency queue used by [`DefaultAssetManager`].
///
/// Most applications interact with it indirectly through [`AssetManager`].
/// [`Self::submit`] either starts an asset immediately when capacity is available
/// or leaves it in `Submitted` status for the worker loop.
/// Proof that the holder is the unique runner of an asset, obtained by an atomic status
/// transition (not-yet-running → `Processing`) under one `AssetData` write lock.
///
/// Exists to give two guarantees a plain flag cannot:
/// - **execute-once**: `run()`/`run_immediately()` are called only by a claim holder,
///   closing the double-run window left by `run_with_future`'s `is_finished()`-only guard;
/// - **cancellation liveness**: if the holder's future is dropped mid-run, `Drop` (while
///   armed) re-parks the asset as `Submitted` and re-submits it so another runner recovers
///   the otherwise-stranded `Processing` asset. `complete()` disarms once `run()` returns.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct RunClaim<E: Environment + 'static> {
    asset: AssetRef<E>,
    /// `Arc` so the Drop repair can reach the queue even after the borrow it came from.
    queue: Arc<JobQueue<E>>,
    /// Keeps the environment alive while the run is in flight: the asset holds it only weakly.
    /// `Option` so the Drop repair can move it into the repair task.
    envref: Option<EnvRef<E>>,
    armed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment + 'static> RunClaim<E> {
    /// Disarm the claim after `run()` returned (Ok or Err); the asset's own terminal or
    /// error status is authoritative from then on, so Drop must not repair.
    pub(crate) fn complete(mut self) {
        self.armed = false;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment + 'static> Drop for RunClaim<E> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The owning future was dropped mid-run (e.g. parent cancellation dropped an
        // inline drain). Spawn a best-effort repair: if the asset is still owned by this
        // (now-gone) runner — `Processing`, or `Dependencies` when it was parked awaiting a
        // child — reset it to Submitted and re-park globally so another runner recovers it.
        let asset = self.asset.clone();
        let queue = self.queue.clone();
        // The repair outlives this claim, so it takes the pin with it.
        let envref = self.envref.take();
        tokio::spawn(async move {
            let _envref = envref;
            let mut lock = asset.data.write().await;
            match lock.status {
                Status::Processing | Status::Dependencies => {
                    let _ = lock.set_status(Status::Submitted);
                    let _ = lock
                        .notification_tx
                        .send(AssetNotificationMessage::StatusChanged(Status::Submitted));
                    drop(lock);
                    let _ = queue.submit(asset.clone()).await;
                }
                Status::None
                | Status::Directory
                | Status::Recipe
                | Status::Submitted
                | Status::Partial
                | Status::Error
                | Status::Storing
                | Status::Ready
                | Status::Expired
                | Status::Cancelled
                | Status::Source
                | Status::Override
                | Status::Volatile => {
                    // Finished or already handled by another path; nothing to repair.
                }
            }
        });
    }
}

/// Execute-once guard for the inline (queue-less) run path.
///
/// The queued [`RunClaim`] re-parks a dropped runner by re-submitting to the job queue. The
/// inline path has no queue to re-submit to, so this guard restores a **re-runnable** status
/// instead: an asset whose runner vanished before finishing must not be left in a status only a
/// live runner can hold — `Processing`, or `Dependencies` when it was parked awaiting a child —
/// where nothing could ever claim it again.
pub(crate) struct InlineRunClaim<E: Environment> {
    asset: AssetRef<E>,
    /// Keeps the environment alive while the run is in flight: the asset holds it only weakly.
    _envref: EnvRef<E>,
    armed: bool,
    /// The asset's [`AssetData::inline_run_abandoned`] mark and notification sender, cloned at
    /// claim time so `Drop` can reach them without the lock.
    abandoned: Arc<AtomicBool>,
    notification_tx: watch::Sender<AssetNotificationMessage>,
}

impl<E: Environment> InlineRunClaim<E> {
    /// Disarms the guard after a completed run, so `Drop` does not undo a finished status.
    pub(crate) fn complete(mut self) {
        self.armed = false;
    }
}

impl<E: Environment> Drop for InlineRunClaim<E> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The runner vanished mid-flight (an error, a cancelled future, a panic unwinding past
        // the claim). Return the asset to a claimable status so a later caller can run it.
        // `try_write` rather than blocking: `Drop` cannot await. When the lock is held, the
        // status cannot be repaired here; the asset is marked abandoned instead and every
        // receiver is woken, so the next inline claim (a parked caller retrying, or a later one)
        // takes the run over. See `try_claim_for_run_inline`.
        //
        // `Dependencies` is repaired alongside `Processing`, exactly as the queued `RunClaim`
        // does. Both are statuses only a live runner can hold, and the runner is gone; leaving
        // `Dependencies` behind is the worse of the two, because `try_claim_for_run_inline`
        // reads it as *active* and refuses the claim, so the asset is not merely un-run but
        // permanently unrunnable. (PR #61 review, comment 2.)
        if let Ok(mut lock) = self.asset.data.try_write() {
            match lock.status {
                Status::Processing | Status::Dependencies if lock.runs_closure => {
                    // The closure was consumed with the run: nothing can run it again, so the
                    // dropped run is final (`specs/design/ad-hoc-closure-asset/`, AC-6).
                    lock.cancel_dropped_closure_run();
                }
                Status::Processing | Status::Dependencies => {
                    let _ = lock.set_status(Status::Recipe);
                    // Observers (a UI reading status) learn of the repair, and a caller parked in
                    // `claim_or_wait_inline` wakes on it, claims the asset and runs it.
                    let _ = lock
                        .notification_tx
                        .send(AssetNotificationMessage::StatusChanged(Status::Recipe));
                }
                Status::None
                | Status::Directory
                | Status::Recipe
                | Status::Submitted
                | Status::Partial
                | Status::Error
                | Status::Storing
                | Status::Ready
                | Status::Expired
                | Status::Cancelled
                | Status::Source
                | Status::Override
                | Status::Volatile => {
                    // Finished, or never entered a running status; nothing to repair.
                }
            }
        } else {
            // The mark is stored before the wake-up, so a woken waiter's retry sees it. The
            // latest message is left as it is: the asset's status has not changed yet.
            self.abandoned.store(true, Ordering::Release);
            self.notification_tx.send_modify(|_| {});
        }
    }
}

impl<E: Environment> AssetRef<E> {
    /// The pin a run claim takes, or — when the environment is already gone — the asset failed
    /// with that error, so a caller waiting on it wakes instead of hanging on `Processing`.
    async fn fail_unless_pinned(&self, envref: Result<EnvRef<E>, Error>) -> Result<EnvRef<E>, Error> {
        match envref {
            Ok(envref) => Ok(envref),
            Err(error) => {
                // In memory only: there is no store to write to without the environment.
                let _ = self.fail_asset_with(error.clone(), false).await;
                Err(error)
            }
        }
    }

    /// Atomically claim the exclusive right to execute this asset's body, without a job queue.
    ///
    /// Available on both targets, unlike [`RunClaim`], which is native-only and needs a
    /// `JobQueue` for its repair. The status match mirrors that one exactly — `Dependencies` is
    /// an *active* state and is therefore not claimable, since its runner is merely parked.
    ///
    /// Returning `None` means someone else is running or has run it; the caller must then
    /// **wait**, not fail. Refusing the second caller is the wrong answer and was tried and
    /// reverted once already (see `INLINE-PATH-LACKS-EXECUTE-ONCE`): a JavaScript `async` command
    /// genuinely yields, so a second legitimate request arrives mid-evaluation and must join the
    /// first rather than be turned away.
    pub(crate) async fn try_claim_for_run_inline(&self) -> Result<Option<InlineRunClaim<E>>, Error> {
        let mut lock = self.data.write().await;
        let take_over = match lock.status {
            Status::None | Status::Recipe | Status::Submitted => {
                lock.inline_run_abandoned.store(false, Ordering::Release);
                true
            }
            // Active, unless the runner's claim was dropped without being able to repair it.
            // A closure run is never taken over: its closure was consumed by the dropped run.
            // Readers end such an asset `Cancelled` (`AssetRef::poll_state`).
            Status::Processing | Status::Dependencies if lock.runs_closure => false,
            Status::Processing | Status::Dependencies => {
                if lock.inline_run_abandoned.swap(false, Ordering::AcqRel) {
                    let _ = lock.metadata.add_log_entry(LogEntry::warning(
                        "previous inline run was dropped; running again".to_string(),
                    ));
                    true
                } else {
                    false
                }
            }
            Status::Directory
            | Status::Partial
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Cancelled
            | Status::Source
            | Status::Override
            | Status::Volatile => false,
        };
        if !take_over {
            return Ok(None);
        }
        lock.set_status(Status::Processing)?;
        let envref = lock.try_get_envref();
        let abandoned = lock.inline_run_abandoned.clone();
        let notification_tx = lock.notification_tx.clone();
        drop(lock);
        let envref = self.fail_unless_pinned(envref).await?;
        Ok(Some(InlineRunClaim {
            asset: self.clone(),
            _envref: envref,
            armed: true,
            abandoned,
            notification_tx,
        }))
    }
}

impl<E: Environment + 'static> AssetRef<E> {
    /// Atomically claim the exclusive right to execute this asset's body.
    ///
    /// Under one `data.write()` lock, an explicit status match (no default arm) either
    /// transitions a not-yet-running asset to `Processing` and returns `Some(RunClaim)`,
    /// or returns `None` if the asset is already running/finished. Invariant: `run()` /
    /// `run_immediately()` are invoked only by claim holders.
    ///
    /// `Status::Dependencies` is an **active** state (set by the interpreter once evaluation
    /// has started and the live runner is parked awaiting a child), so it is treated like
    /// `Processing` — NOT claimable. Claiming it would let a second waiter re-run an asset
    /// whose runner is merely parked, breaking the execute-once guarantee. A runner dropped
    /// while parked in `Dependencies` is recovered by the `RunClaim` Drop repair, which
    /// re-parks it as `Submitted`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) async fn try_claim_for_run(
        &self,
        queue: &Arc<JobQueue<E>>,
    ) -> Result<Option<RunClaim<E>>, Error> {
        let mut lock = self.data.write().await;
        match lock.status {
            Status::None | Status::Recipe | Status::Submitted => {
                lock.set_status(Status::Processing)?;
                let envref = lock.try_get_envref();
                drop(lock);
                let envref = self.fail_unless_pinned(envref).await?;
                Ok(Some(RunClaim {
                    asset: self.clone(),
                    queue: queue.clone(),
                    envref: Some(envref),
                    armed: true,
                }))
            }
            Status::Directory
            | Status::Processing
            | Status::Dependencies
            | Status::Partial
            | Status::Error
            | Status::Storing
            | Status::Ready
            | Status::Expired
            | Status::Cancelled
            | Status::Source
            | Status::Override
            | Status::Volatile => Ok(None),
        }
    }
}

/// Bounded-concurrency execution queue behind [`DefaultAssetManager`] (native only).
///
/// Holds submitted assets, runs at most `capacity` of them at a time, and keeps a per-dependent
/// local queue so a dependency that cannot get a slot is still drained inline by the asset waiting
/// for it. Framework infrastructure: applications reach it only indirectly, through
/// [`AssetManager`]. The inline managers have no queue at all — see
/// [`AssetManager::eval_mode`].
#[cfg(not(target_arch = "wasm32"))]
pub struct JobQueue<E: Environment> {
    /// Parked and running jobs, each with the environment pin that keeps a job alive while
    /// nothing else holds the environment; released by `cleanup_completed_internal`.
    jobs: Arc<Mutex<Vec<(AssetRef<E>, EnvRef<E>)>>>,
    running_count: Arc<AtomicUsize>,
    notify: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    capacity: usize,
    /// Per-dependent local dependency queues, keyed by the DEPENDENT asset id.
    /// Created lazily on the no-capacity fallback and removed when drained or when the
    /// dependent finishes — zero per-asset cost on the common path.
    local_deps: Arc<Mutex<HashMap<u64, VecDeque<AssetRef<E>>>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<E: Environment + 'static> JobQueue<E> {
    /// Create a new job queue with the specified capacity
    pub fn new(capacity: usize) -> Self {
        JobQueue {
            jobs: Arc::new(Mutex::new(Vec::new())),
            running_count: Arc::new(AtomicUsize::new(0)),
            notify: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
            capacity,
            local_deps: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Get current number of running jobs
    pub fn running_count(&self) -> usize {
        self.running_count.load(Ordering::SeqCst)
    }

    /// Submit an asset for processing.
    ///
    /// Public semantics unchanged: start immediately if capacity allows, otherwise park
    /// the asset globally as `Submitted` for the worker loop. Reimplemented over
    /// internal `try_to_start_immediately` method.
    pub async fn submit(self: &Arc<Self>, asset: AssetRef<E>) -> Result<(), Error> {
        if !self.try_to_start_immediately(&asset).await? {
            // No capacity — park globally as Submitted so the worker runs it later.
            asset.submitted().await?;
            self.notify.notify_one();
        }
        Ok(())
    }

    /// Try to start `asset` on a reserved capacity slot right now.
    ///
    /// Returns `Ok(true)` when the asset is being taken care of — either a slot was
    /// reserved and the asset was atomically claimed and spawned, or it was already
    /// claimed/finished elsewhere (any reserved slot released). Returns `Ok(false)` on
    /// no capacity, in which case the caller must guarantee progress (park globally in
    /// `submit`, or enqueue on the parent's local dependency queue).
    pub(crate) async fn try_to_start_immediately(
        self: &Arc<Self>,
        asset: &AssetRef<E>,
    ) -> Result<bool, Error> {
        let asset_id = asset.id();
        let envref = asset.try_get_envref().await?;

        // Dedup-register in the global jobs list (as submit did before).
        self.pin(asset, envref).await;
        self.notify.notify_one();

        // Reserve a capacity slot via CAS.
        let current = self.running_count.load(Ordering::SeqCst);
        if current >= self.capacity {
            return Ok(false);
        }
        if self
            .running_count
            .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            // Lost the reservation race — let the caller guarantee progress.
            return Ok(false);
        }

        // Slot reserved: atomically claim the asset for running.
        match asset.try_claim_for_run(self).await? {
            Some(claim) => {
                let asset_clone = asset.clone();
                let running_count = self.running_count.clone();
                let notify = self.notify.clone();
                let queue = self.clone();
                eprintln!("Starting asset job {} immediately", asset_id);
                tokio::spawn(async move {
                    let _ = asset_clone.run(None).await;
                    running_count.fetch_sub(1, Ordering::SeqCst);
                    notify.notify_one();
                    // Re-park any undrained local dependencies of the finished asset so
                    // waiters are never stranded (shared re-park; the manager refines this
                    // for non-shared entries at its cleanup point). Re-parked directly
                    // (not via submit) to avoid recursing into try_to_start_immediately.
                    for dep in queue.take_local_dependencies(asset_id).await {
                        let _ = queue.repark_as_submitted(&dep).await;
                    }
                    // Completed only now: the claim's pin keeps the environment alive for the
                    // re-parks above. The asset is finished, so the repair has nothing to do.
                    claim.complete();
                    eprintln!("Asset job {} finished", asset_clone.id());
                });
                Ok(true)
            }
            None => {
                // Already claimed/finished elsewhere — release the reserved slot.
                self.running_count.fetch_sub(1, Ordering::SeqCst);
                Ok(true)
            }
        }
    }

    /// Re-park `asset` globally as `Submitted` for the worker loop, without attempting an
    /// immediate start. Non-recursive counterpart used by cleanup paths (avoids recursing
    /// through `try_to_start_immediately`).
    async fn repark_as_submitted(&self, asset: &AssetRef<E>) -> Result<(), Error> {
        let envref = asset.try_get_envref().await?;
        self.pin(asset, envref).await;
        asset.submitted().await?;
        self.notify.notify_one();
        Ok(())
    }

    /// Push `dep` onto the local dependency queue of dependent `parent_id`
    /// (lazily creating the entry; dedup by asset id within that queue).
    pub(crate) async fn push_local_dependency(&self, parent_id: u64, dep: &AssetRef<E>) {
        let mut map = self.local_deps.lock().await;
        let queue = map.entry(parent_id).or_insert_with(VecDeque::new);
        let dep_id = dep.id();
        if !queue.iter().any(|a| a.id() == dep_id) {
            queue.push_back(dep.clone());
        }
    }

    /// Pop the next local dependency of `parent_id`, if any (removing the map entry when
    /// the queue becomes empty).
    pub(crate) async fn pop_local_dependency(&self, parent_id: u64) -> Option<AssetRef<E>> {
        let mut map = self.local_deps.lock().await;
        let result = map.get_mut(&parent_id).and_then(|q| q.pop_front());
        if let Some(q) = map.get(&parent_id) {
            if q.is_empty() {
                map.remove(&parent_id);
            }
        }
        result
    }

    /// Remove and return all remaining local dependencies of `parent_id` (terminal cleanup).
    pub(crate) async fn take_local_dependencies(&self, parent_id: u64) -> Vec<AssetRef<E>> {
        let mut map = self.local_deps.lock().await;
        map.remove(&parent_id)
            .map(|q| q.into_iter().collect())
            .unwrap_or_default()
    }

    /// Count how many jobs are currently running (from atomic counter)
    pub fn pending_jobs_count_sync(&self) -> usize {
        self.running_count.load(Ordering::SeqCst)
    }

    /// Count how many jobs are in the queue (any status)
    pub async fn queued_jobs_count(&self) -> usize {
        let jobs = self.jobs.lock().await;
        jobs.len()
    }

    /// Count how many jobs are waiting (Submitted status)
    pub async fn waiting_jobs_count(&self) -> usize {
        let jobs = self.jobs.lock().await;
        let mut count = 0;
        for (asset, _) in jobs.iter() {
            if asset.status().await == Status::Submitted {
                count += 1;
            }
        }
        count
    }

    /// Start processing jobs up to capacity
    pub async fn run(self: Arc<Self>) {
        eprintln!("Starting job queue");
        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                self.release_pins().await;
                return;
            }
            // Check if we can start more jobs
            if self.running_count.load(Ordering::SeqCst) < self.capacity {
                let candidates = {
                    let jobs = self.jobs.lock().await;
                    jobs.iter().map(|(asset, _)| asset.clone()).collect::<Vec<_>>()
                };

                for asset in candidates {
                    if self.running_count.load(Ordering::SeqCst) >= self.capacity {
                        break;
                    }
                    if asset.status().await == Status::Submitted {
                        // One primitive reserves the slot, atomically claims, and spawns.
                        // `false` = no capacity (stop this pass); an asset already claimed
                        // by an inline drain returns `true` without a double spawn and is
                        // removed from `jobs` on the next cleanup pass. This removes the
                        // former TOCTOU between the status read and set_status(Processing).
                        match self.try_to_start_immediately(&asset).await {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => {
                                eprintln!("Failed to start asset {}: {}", asset.id(), e);
                            }
                        }
                    }
                }
            }

            let removed = self.cleanup_completed_internal().await;
            if removed > 0 {
                eprintln!("Cleaned up {} finished jobs", removed);
            }

            self.notify.notified().await;
        }
    }

    /// Signals the worker loop to stop and wakes everything waiting on the queue.
    ///
    /// Assets already running are not cancelled; the loop stops taking new ones. Submitting after
    /// this leaves an asset parked in `Submitted` with nothing to start it.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        // A permit too: the loop may be between its shutdown check and its wait — notably when
        // the environment is dropped by the loop's own cleanup — and `notify_waiters` stores none.
        self.notify.notify_one();
    }

    /// Registers `asset` in the jobs list with its environment pin, once per asset.
    ///
    /// After shutdown nothing is pinned: no cleanup pass would ever release it. The flag is read
    /// under the lock that [`Self::release_pins`] takes, so a pin is either taken by that release
    /// or never added.
    async fn pin(&self, asset: &AssetRef<E>, envref: EnvRef<E>) {
        let unused = {
            let mut jobs = self.jobs.lock().await;
            let id = asset.id();
            if self.shutdown.load(Ordering::SeqCst) || jobs.iter().any(|(a, _)| a.id() == id) {
                Some(envref)
            } else {
                jobs.push((asset.clone(), envref));
                None
            }
        };
        // Released outside the lock: it may be the environment's last reference.
        drop(unused);
    }

    /// Drops every pin once the loop stops, since no cleanup pass will run after it. A job still
    /// running keeps its environment through its own context until it finishes; a parked job will
    /// never start, so it keeps nothing. A pin left here would hold the environment, which owns
    /// this queue, for good.
    async fn release_pins(&self) {
        let pinned = std::mem::take(&mut *self.jobs.lock().await);
        // Released outside the lock, as in `cleanup_completed_internal`.
        drop(pinned);
    }

    /// Internal cleanup method that doesn't require &mut self
    async fn cleanup_completed_internal(&self) -> usize {
        let finished = {
            let mut jobs = self.jobs.lock().await;
            let mut keep = Vec::new();
            let mut finished = Vec::new();
            for entry in jobs.drain(..) {
                if entry.0.status().await.is_finished() {
                    finished.push(entry);
                } else {
                    keep.push(entry);
                }
            }
            *jobs = keep;
            finished
        };
        // Released outside the lock: the last pin may drop the environment, and with it the
        // manager that owns this queue.
        finished.len()
    }

    /// Clean up completed jobs (Ready or Error status)
    /// Returns the number of jobs removed
    pub async fn cleanup_completed(&self) -> usize {
        self.cleanup_completed_internal().await
    }
}

/// Spawn-free, timer-free asset manager.
///
/// Every evaluation runs in the caller's task. There is no `JobQueue`,
/// expiration monitor, or background manager loop. Expiration is checked lazily
/// when an asset is requested. This implementation supports browser execution and
/// can also be used for deterministic inline evaluation on native targets.
pub struct ImmediateAssetManager<E: Environment> {
    id: std::sync::atomic::AtomicU64,
    /// Supplied at construction and held weakly; see [`DefaultAssetManager`].
    envref: Weak<E>,
    // Plain maps behind std Mutex: locked only for brief SYNC get/insert/remove, NEVER across an
    // `.await` (the guard is `!Send`, which statically enforces this on native).
    assets: std::sync::Mutex<std::collections::HashMap<Key, AssetRef<E>>>,
    /// Serializes keyed map mutations with their durable store work.
    key_mutation_lock: tokio::sync::Mutex<()>,
    query_assets: std::sync::Mutex<std::collections::HashMap<Query, AssetRef<E>>>,
    dependency_manager: crate::dependencies::DependencyManager<E>,
    /// Whether `start()` has completed at least once. An `AtomicBool` rather than the
    /// `tokio::sync::OnceCell` this used to be: a one-shot cell would foreclose
    /// [`AssetManager::refresh_command_versions`], and startup is no longer asynchronous.
    started: std::sync::atomic::AtomicBool,
    dependency_audit: DependencyAuditPolicy,
    verify_versions: VersionVerification,
    external_change: ExternalChangePolicy,
    /// Caching strategies and the cut switch, read by the trait accessors
    /// (`specs/design/plan-policy/`).
    recipe_cache_strategy: CacheStrategy,
    query_cache_strategy: CacheStrategy,
    cut_predecessors: bool,
    /// The stale-run policy (`specs/design/cancel-superseded-evaluations/`).
    stale_run_cancel_window: std::time::Duration,
    detached_runs: DetachedRuns<E>,
}

impl<E: Environment> ImmediateAssetManager<E> {
    /// Sets the policies read by the trait accessors. Called by the builder before sharing.
    pub(crate) fn with_policies(
        mut self,
        options: &crate::environment_builder::AssetManagerOptions,
    ) -> Self {
        self.dependency_audit = options.dependency_audit;
        self.verify_versions = options.verify_versions;
        self.external_change = options.external_change;
        self.recipe_cache_strategy = options.recipe_cache_strategy;
        self.query_cache_strategy = options.query_cache_strategy;
        self.cut_predecessors = options.cut_predecessors();
        self.stale_run_cancel_window = options.stale_run_cancel_window();
        self
    }

    /// Atomically claims an empty keyed asset slot.
    pub(crate) async fn try_insert_key_asset(&self, key: &Key, asset: AssetRef<E>) -> bool {
        let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        match map.entry(key.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(asset);
                true
            }
            std::collections::hash_map::Entry::Occupied(_) => false,
        }
    }

    /// Creates an inline manager for an environment that already exists.
    ///
    /// Spawns nothing and needs no Tokio runtime, which is what the browser requires.
    pub fn new(envref: EnvRef<E>) -> Self {
        ImmediateAssetManager {
            id: std::sync::atomic::AtomicU64::new(1000),
            envref: Arc::downgrade(&envref.0),
            assets: std::sync::Mutex::new(std::collections::HashMap::new()),
            key_mutation_lock: tokio::sync::Mutex::new(()),
            query_assets: std::sync::Mutex::new(std::collections::HashMap::new()),
            dependency_manager: crate::dependencies::DependencyManager::new(),
            started: std::sync::atomic::AtomicBool::new(false),
            dependency_audit: DependencyAuditPolicy::default(),
            verify_versions: VersionVerification::default(),
            external_change: ExternalChangePolicy::default(),
            recipe_cache_strategy: CacheStrategy::default(),
            query_cache_strategy: CacheStrategy::default(),
            cut_predecessors: true,
            stale_run_cancel_window: std::time::Duration::from_millis(
                crate::environment_builder::DEFAULT_STALE_RUN_CANCEL_WINDOW_MS,
            ),
            detached_runs: DetachedRuns::new(),
        }
    }

    fn next_id(&self) -> u64 {
        self.id.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// # Panics
    ///
    /// When the environment was dropped; see [`DefaultAssetManager::get_envref`].
    fn envref(&self) -> EnvRef<E> {
        expect_envref(&self.envref)
    }

    fn try_envref(&self) -> Result<EnvRef<E>, Error> {
        upgrade_envref(&self.envref)
    }

    /// Builds a fresh volatile asset that is deliberately inserted in no map.
    ///
    /// `key` must come from the caller: this serves both a keyed caller and a query caller, so the
    /// answer cannot be derived here — which is exactly the conflation the recorded key removes.
    async fn make_volatile(&self, recipe_src: Recipe, key: Option<Key>) -> AssetRef<E> {
        let asset_ref = AssetRef::new_from_recipe(self.next_id(), recipe_src, key, self.envref());
        {
            let mut data = asset_ref.data.write().await;
            data.is_volatile = true;
            if let Metadata::MetadataRecord(ref mut mr) = data.metadata {
                mr.is_volatile = true;
            }
        }
        asset_ref
    }

    async fn get_query_asset(&self, query: &Query) -> Result<AssetRef<E>, Error> {
        self.get_query_asset_for(query, QueryAssetOrigin::TopLevel).await
    }

    /// The query branch of `get_asset`, for `origin`: settle the asset, and run a fresh one inline.
    async fn get_query_asset_run(
        &self,
        query: &Query,
        origin: QueryAssetOrigin,
    ) -> Result<AssetRef<E>, Error> {
        match self.settle_query(query, origin).await? {
            Settled::Available(assetref) => Ok(assetref),
            Settled::NeedsRun(assetref) => {
                let session = assetref.evaluation_session_or_begin().await;
                match origin {
                    QueryAssetOrigin::TopLevel => {
                        let graph = match crate::interpreter::make_plan(self.try_envref()?, query.clone()).await {
                            Ok(plan) => crate::plan::upstream_graph(self.try_envref()?, &plan, None).await,
                            Err(error) => Err(error),
                        };
                        self.prime_upstream(&session, graph).await?;
                    }
                    QueryAssetOrigin::Dependency(_) => {}
                }
                // Backstop against re-entry: if this asset is already being run inline on this
                // manager, running it again is the recursion `owned_key_asset` exists to prevent.
                // Report it instead of exhausting the stack.
                assetref.run_inline(None).await?;
                Ok(assetref)
            }
        }
    }

    /// Evaluates the static upstream of a top-level asset bottom-up, in `session`, before the asset
    /// itself runs, so the evaluation of a cold chain nests one level instead of one per link
    /// (`dependency-resolved-once-per-evaluation`). The inline manager cannot give each
    /// dependency a task of its own, as the queued manager does.
    ///
    /// The walk goes top-down from what the asset reads and settles each key: a key that is
    /// finished or fast-tracked from the store is available, and nothing upstream of it is
    /// touched; a volatile key is left to the normal run; every other key is collected. The
    /// collected keys then run in post-order, each pinned in `session`, so each finds what it
    /// reads already evaluated. A failure stops the evaluation at once with that key's own error,
    /// leaving the keys downstream of it unevaluated (decision 4). A `graph` that could not be
    /// built (a recipe cycle, a plan error) primes nothing: the normal run reports the problem.
    async fn prime_upstream(
        &self,
        session: &EvaluationSessionRef<E>,
        graph: Result<crate::plan::UpstreamGraph, Error>,
    ) -> Result<(), Error> {
        let Ok(graph) = graph else {
            return Ok(());
        };
        let nodes: HashMap<Key, crate::plan::UpstreamNode> = graph
            .nodes
            .into_iter()
            .map(|node| (node.key.clone(), node))
            .collect();
        let mut visited: HashSet<Key> = HashSet::new();
        let mut order: Vec<(Key, AssetRef<E>)> = Vec::new();
        // `Some(asset)` marks a key whose reads have all been pushed above it: it is emitted
        // once they are done, which gives the post-order.
        let mut stack: Vec<(Key, Option<AssetRef<E>>)> =
            graph.roots.into_iter().rev().map(|key| (key, None)).collect();
        while let Some((key, settled)) = stack.pop() {
            if let Some(asset) = settled {
                order.push((key, asset));
                continue;
            }
            if !visited.insert(key.clone()) {
                continue;
            }
            let Some(node) = nodes.get(&key) else {
                continue; // no recipe serves it: nothing to evaluate ahead
            };
            if node.volatile {
                continue;
            }
            match self.settle(&key).await? {
                Settled::Available(_) => {}
                Settled::NeedsRun(asset) => {
                    stack.push((key.clone(), Some(asset)));
                    for read in node.reads.iter().rev() {
                        stack.push((read.clone(), None));
                    }
                }
            }
        }
        for (key, asset) in order {
            asset.adopt_evaluation_session(session).await;
            let asset = session
                .pin(DependencyKey::from(&Query::from(&key)), asset)
                .await;
            let run = asset.run_inline(None).await;
            match asset.status().await {
                Status::Error | Status::Cancelled => {
                    let cause = asset.stored_error().await;
                    return Err(match (cause, run) {
                        (Some(cause), _) => cause,
                        (None, Err(error)) => error,
                        (None, Ok(())) => Error::general_error(format!(
                            "Dependency {} did not produce a value",
                            key
                        ))
                        .with_key(&key),
                    });
                }
                Status::None
                | Status::Directory
                | Status::Recipe
                | Status::Submitted
                | Status::Dependencies
                | Status::Processing
                | Status::Partial
                | Status::Storing
                | Status::Ready
                | Status::Expired
                | Status::Source
                | Status::Override
                | Status::Volatile => run?,
            }
        }
        Ok(())
    }

    /// Run a dependency of `parent` that settled as [`Settled::NeedsRun`], inside `parent`'s
    /// evaluation session. A failed evaluation is returned as the asset, which records the
    /// failure, so the session pins it and the dependent receives its error through
    /// `wait_for_dependency`. Any other error (the re-entry backstop, infrastructure) propagates.
    async fn run_dependency(&self, parent: &AssetRef<E>, asset: AssetRef<E>) -> Result<AssetRef<E>, Error> {
        if let Some(session) = parent.evaluation_session().await {
            asset.adopt_evaluation_session(&session).await;
        }
        match asset.run_inline(None).await {
            Ok(()) => Ok(asset),
            Err(error) => {
                if matches!(asset.status().await, Status::Error | Status::Cancelled) {
                    Ok(asset)
                } else {
                    Err(error)
                }
            }
        }
    }

    /// The query half of `get_asset` up to running, for `origin`: resolve the asset, evict a
    /// stale-terminal one, expire one whose deadline passed, and serve a finished one. A fresh
    /// asset that has to run comes back as [`Settled::NeedsRun`], not yet run.
    async fn settle_query(&self, query: &Query, origin: QueryAssetOrigin) -> Result<Settled<E>, Error> {
        loop {
            let assetref = self.get_query_asset_for(query, origin).await?;
            let status = assetref.status().await;
            if matches!(
                status,
                Status::Expired | Status::Error | Status::Cancelled | Status::Volatile
            ) {
                let asset_id = assetref.id();
                let mut map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(query) {
                    if existing.id() == asset_id {
                        map.remove(query);
                    }
                }
                drop(map);
                continue;
            }
            if status.is_finished() {
                // Lazy expiration-on-access (replaces the monitor task).
                if status == Status::Ready && assetref.expiration_time().await.is_expired() {
                    // Lazy expiration-on-access: the deadline, not the status, decides
                    // (`IMMEDIATE-MANAGER-LAZY-DEADLINE-EXPIRY-NEVER-FIRES`; this used to test
                    // `is_expired()`, i.e. the status, which can never be `Expired` here).
                    // Laziness is how the expiry is discovered; once it is known, the consequences
                    // follow, so it cascades to dependents as the queued monitor does
                    // (`IMMEDIATE-MANAGER-LAZY-DEADLINE-EXPIRY-DOES-NOT-CASCADE`, fixed). The
                    // cascade takes no `key_mutation_lock`, so it runs before the lock below.
                    let expiration_time = assetref.expiration_time().await;
                    let _ = assetref
                        .expire_with_reason(ExpiryReason::Direct {
                            cause: ExpiryCause::Deadline { expiration_time },
                        })
                        .await;
                    let mut map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
                    let asset_id = assetref.id();
                    if let Some(existing) = map.get(query) {
                        if existing.id() == asset_id {
                            map.remove(query);
                        }
                    }
                    drop(map);
                    continue;
                }
                return Ok(Settled::Available(assetref));
            }
            return Ok(Settled::NeedsRun(assetref));
        }
    }

    /// The keyed half of `get` up to running: resolve the asset, evict a stale-terminal one,
    /// expire one whose deadline passed, and serve a finished or fast-tracked one. A fresh asset
    /// that has to run comes back as [`Settled::NeedsRun`], not yet run.
    async fn settle(&self, key: &Key) -> Result<Settled<E>, Error> {
        loop {
            let asset_ref = self.get_resource_asset(key).await?;
            let status = asset_ref.status().await;
            if matches!(
                status,
                Status::Expired | Status::Error | Status::Cancelled | Status::Volatile | Status::Directory
            ) {
                let asset_id = asset_ref.id();
                let _mutation = self.key_mutation_lock.lock().await;
                let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(key) {
                    if existing.id() == asset_id {
                        map.remove(key);
                    }
                }
                drop(map);
                continue;
            }
            if status.is_finished() {
                if status == Status::Ready && asset_ref.expiration_time().await.is_expired() {
                    // Lazy expiration-on-access: the deadline, not the status, decides
                    // (`IMMEDIATE-MANAGER-LAZY-DEADLINE-EXPIRY-NEVER-FIRES`; this used to test
                    // `is_expired()`, i.e. the status, which can never be `Expired` here).
                    // Laziness is how the expiry is discovered; once it is known, the consequences
                    // follow, so it cascades to dependents as the queued monitor does
                    // (`IMMEDIATE-MANAGER-LAZY-DEADLINE-EXPIRY-DOES-NOT-CASCADE`, fixed). The
                    // cascade takes no `key_mutation_lock`, so it runs before the lock below.
                    let expiration_time = asset_ref.expiration_time().await;
                    let _ = asset_ref
                        .expire_with_reason(ExpiryReason::Direct {
                            cause: ExpiryCause::Deadline { expiration_time },
                        })
                        .await;
                    let asset_id = asset_ref.id();
                    let _mutation = self.key_mutation_lock.lock().await;
                    let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(existing) = map.get(key) {
                        if existing.id() == asset_id {
                            map.remove(key);
                        }
                    }
                    drop(map);
                    continue;
                }
                return Ok(Settled::Available(asset_ref));
            }
            if asset_ref.fast_track().await? {
                return Ok(Settled::Available(asset_ref));
            }
            return Ok(Settled::NeedsRun(asset_ref));
        }
    }

    /// The inline counterpart of `DefaultAssetManager::get_query_asset_for`: the same decision,
    /// from the same plan, so both managers keep the same assets.
    async fn get_query_asset_for(
        &self,
        query: &Query,
        origin: QueryAssetOrigin,
    ) -> Result<AssetRef<E>, Error> {
        let plan = crate::interpreter::make_plan(self.try_envref()?, query.clone()).await?;
        if plan.is_volatile {
            return Ok(self.make_volatile(query.into(), None).await);
        }
        {
            let map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(query) {
                return Ok(existing.clone());
            }
        }
        let retention = QueryRetention::decide(origin, self.query_cache_strategy(), &plan);
        if !retention.registers() {
            return Ok(retention.unregistered(self.next_id(), query, self.try_envref()?).await);
        }
        let asset_ref =
            AssetRef::new_from_recipe(self.next_id(), retention.recipe(query), None, self.try_envref()?);
        let mut map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(query) {
            return Ok(existing.clone());
        }
        map.insert(query.clone(), asset_ref.clone());
        Ok(asset_ref)
    }

    /// Builds the ad-hoc key recipe a fresh resource asset is constructed with, carrying the
    /// `stored`/`cached` flags resolved from the key's real recipe by [`Self::get_resource_asset`].
    /// See [`DefaultAssetManager::ad_hoc_resource_recipe`] for the same construction there.
    fn ad_hoc_resource_recipe(
        key: &Key,
        stored: Option<bool>,
        cached: Option<CacheStrategy>,
    ) -> Recipe {
        let mut recipe: Recipe = key.into();
        recipe.stored = stored;
        recipe.cached = cached;
        recipe
    }

    /// Returns a resource asset.
    ///
    /// Resolves the key's recipe once — through `recipe_opt`, as `is_volatile` already did
    /// internally — and carries its `stored`/`cached` flags into the constructed asset's
    /// metadata before anything can persist it. Neither flag makes the asset volatile.
    async fn get_resource_asset(&self, key: &Key) -> Result<AssetRef<E>, Error> {
        let recipe = self.recipe_opt(key).await?;
        let is_volatile = match &recipe {
            Some(recipe) => recipe.is_volatile(self.try_envref()?).await?,
            None => false,
        };
        let (stored, cached) = match &recipe {
            Some(recipe) => (recipe.stored, recipe.cached),
            None => (None, None),
        };

        if is_volatile {
            return Ok(self
                .make_volatile(
                    Self::ad_hoc_resource_recipe(key, stored, cached),
                    Some(key.clone()),
                )
                .await);
        }

        // The recipe strategy governs a recipe evaluation: a key with no recipe (plain data) is
        // kept as before.
        let keeps_result = match &recipe {
            Some(recipe) => recipe
                .effective_cache_strategy(self.recipe_cache_strategy())
                .keeps_result(),
            None => true,
        };
        if !keeps_result {
            // An asset that already exists — a value installed by `set_state`, say — is reused
            // under every strategy; only a new one goes unregistered.
            if let Some(existing) = self.lookup_key_asset(key) {
                return Ok(existing);
            }
            // A strategy keeping no result, non-volatile: a fresh, unregistered asset per
            // request, modeled on the volatile path above but not marked volatile.
            let asset = AssetRef::new_from_recipe(
                self.next_id(),
                Self::ad_hoc_resource_recipe(key, stored, cached),
                Some(key.clone()),
                self.try_envref()?,
            );
            let strategy = cached.unwrap_or(self.recipe_cache_strategy());
            mark_unregistered(
                &asset,
                &format!(
                    "Not cached for reuse: the recipe cache strategy '{strategy}' keeps no result"
                ),
            )
            .await;
            return Ok(asset);
        }

        {
            let map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(key) {
                return Ok(existing.clone());
            }
        }
        let _mutation = self.key_mutation_lock.lock().await;
        let asset_ref = AssetRef::new_from_recipe(
            self.next_id(),
            Self::ad_hoc_resource_recipe(key, stored, cached),
            Some(key.clone()),
            self.try_envref()?,
        );
        let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(key) {
            return Ok(existing.clone());
        }
        map.insert(key.clone(), asset_ref.clone());
        Ok(asset_ref)
    }
}

/// What [`ImmediateAssetManager`] found for a requested asset before running anything.
enum Settled<E: Environment> {
    /// Finished, or fast-tracked from the store: nothing to run.
    Available(AssetRef<E>),
    /// A fresh asset that has to be evaluated.
    NeedsRun(AssetRef<E>),
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<E: Environment> AssetManager<E> for ImmediateAssetManager<E> {
    fn dependency_audit_policy(&self) -> DependencyAuditPolicy {
        self.dependency_audit
    }
    fn version_verification(&self) -> VersionVerification {
        self.verify_versions
    }
    fn external_change_policy(&self) -> ExternalChangePolicy {
        self.external_change
    }
    fn recipe_cache_strategy(&self) -> CacheStrategy {
        self.recipe_cache_strategy
    }
    fn query_cache_strategy(&self) -> CacheStrategy {
        self.query_cache_strategy
    }
    fn cut_predecessors(&self) -> bool {
        self.cut_predecessors
    }
    fn stale_run_cancel_window(&self) -> std::time::Duration {
        self.stale_run_cancel_window
    }
    fn detached_runs(&self) -> Option<&DetachedRuns<E>> {
        Some(&self.detached_runs)
    }
    async fn owned_key_asset(&self, key: &Key) -> Option<AssetRef<E>> {
        let asset = self.lookup_key_asset(key)?;
        if !asset.is_volatile().await {
            return Some(asset);
        }
        let _mutation = self.key_mutation_lock.lock().await;
        self.remove_key_asset_if(key, asset.id()).await;
        None
    }

    async fn to_override(&self, key: &Key) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        if let Some(asset_ref) = self.lookup_key_asset(key) {
            asset_ref.to_override().await?;
            match asset_ref.persistence_status().await {
                PersistenceStatus::Persisted => {
                    let metadata = asset_ref.get_metadata().await?;
                    self.try_envref()?
                        .get_async_store()
                        .set_metadata(key, &metadata)
                        .await?;
                }
                PersistenceStatus::NonSerializable => {}
                PersistenceStatus::NotPersisted | PersistenceStatus::None => {
                    asset_ref.persist_with_status_tracking(false).await;
                }
            }
            return Ok(());
        }
        let store = self.try_envref()?.get_async_store();
        if !store.contains(key).await? {
            return Err(Error::key_not_found(key));
        }
        let (_binary, mut metadata) = store.get(key).await?;
        if !metadata.status().has_data() {
            return Err(Error::key_not_found(key));
        }
        if metadata.status() == Status::Source {
            // A user value is already authoritative; as `AssetRef::to_override`, a no-op.
            return Ok(());
        }
        metadata.set_status(Status::Override)?;
        store.set_metadata(key, &metadata).await?;
        Ok(())
    }

    async fn get_asset(&self, query: &Query) -> Result<AssetRef<E>, Error> {
        if let Some(key) = query.key() {
            return self.get(&key).await;
        }
        self.get_query_asset_run(query, QueryAssetOrigin::TopLevel).await
    }

    /// Overridden (the trait default delegates to `get_asset`) so that a non-keyed dependency is
    /// created under its creator's caching strategy, as `DefaultAssetManager`'s override does.
    /// Runs the dependency inline in `parent`'s evaluation session, and returns it even when its
    /// evaluation failed (see the trait method).
    async fn get_dependency_asset(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
    ) -> Result<AssetRef<E>, Error> {
        let settled = match query.key() {
            Some(key) => self.settle(&key).await?,
            None => {
                let creator = parent.cache_strategy().await;
                self.settle_query(query, QueryAssetOrigin::Dependency(creator))
                    .await?
            }
        };
        match settled {
            Settled::Available(asset) => Ok(asset),
            Settled::NeedsRun(asset) => self.run_dependency(parent, asset).await,
        }
    }

    async fn apply(
        &self,
        recipe: Recipe,
        to: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        let graph = match recipe.to_plan(self.try_envref()?.get_command_metadata_registry()) {
            Ok(plan) => crate::plan::upstream_graph(self.try_envref()?, &plan, None).await,
            Err(error) => Err(error),
        };
        let asset_ref = AssetData::new_ext(self.next_id(), recipe, to, None, self.try_envref()?).to_ref();
        let session = asset_ref.evaluation_session_or_begin().await;
        self.prime_upstream(&session, graph).await?;
        asset_ref.run_inline(payload).await?;
        Ok(asset_ref)
    }

    /// As [`Self::apply`], inside `parent`'s evaluation session.
    async fn apply_for(
        &self,
        parent: &AssetRef<E>,
        recipe: Recipe,
        to: State<E::Value>,
        payload: Option<E::Payload>,
    ) -> Result<AssetRef<E>, Error> {
        let asset_ref = AssetData::new_ext(self.next_id(), recipe, to, None, self.try_envref()?).to_ref();
        if let Some(session) = parent.evaluation_session().await {
            asset_ref.adopt_evaluation_session(&session).await;
        }
        // A failure is recorded in the asset (see the trait method).
        let _ = asset_ref.run_inline(payload).await;
        Ok(asset_ref)
    }

    /// Inline: evaluate, and return the asset even when the evaluation failed (the failure is
    /// recorded in the asset, which is what a caller following it needs).
    async fn apply_queued(&self, recipe: Recipe, to: State<E::Value>) -> Result<AssetRef<E>, Error> {
        let asset_ref = AssetData::new_ext(self.next_id(), recipe, to, None, self.try_envref()?).to_ref();
        // An error is already recorded in the asset's status and metadata.
        let _ = asset_ref.run_inline(None).await;
        Ok(asset_ref)
    }

    /// Inline counterpart of `DefaultAssetManager`'s override.
    ///
    /// This manager inherits the trait-default `get_dependency_asset` (which delegates to
    /// `get_asset`), but the payload variant must be implemented here: `get_asset` has no
    /// payload parameter, so delegating would silently drop it.
    async fn get_dependency_asset_with_payload(
        &self,
        parent: &AssetRef<E>,
        query: &Query,
        payload: Option<E::Payload>,
        payload_path: Vec<Query>,
    ) -> Result<AssetRef<E>, Error> {
        let _ = parent;
        // Volatile by construction, so this is a fresh unshared asset in no map.
        // Keys are a payload boundary: a payload is per-call caller context and is deliberately
        // not part of an asset's identity, so it cannot reach a keyed asset. Resolving a key here
        // would hand back the *map-registered* asset and then run it with a payload, leaving a
        // payload-evaluated value in the key map for the next caller to receive without one.
        // Unreachable at HEAD — a pure key query reports `PayloadRequirement::None` — so this
        // names the boundary rather than serving a case.
        if query.key().is_some() {
            return Err(Error::general_error(format!(
                "Query '{}' is a key and cannot be evaluated with a payload: a payload does not \
                 cross a key boundary, so a keyed asset would become unreusable while remaining \
                 in the key map.",
                query.encode()
            ))
            .with_query(query));
        }
        let asset = self.get_query_asset(query).await?;
        asset.set_payload_path(payload_path).await;
        asset.run_inline(payload).await?;
        Ok(asset)
    }

    async fn get(&self, key: &Key) -> Result<AssetRef<E>, Error> {
        match self.settle(key).await? {
            Settled::Available(asset_ref) => Ok(asset_ref),
            Settled::NeedsRun(asset_ref) => {
                let session = asset_ref.evaluation_session_or_begin().await;
                let graph = crate::plan::key_upstream_graph(self.try_envref()?, key).await;
                self.prime_upstream(&session, graph).await?;
                // Backstop against re-entry — see the note in `get_asset`.
                asset_ref.run_inline(None).await?;
                Ok(asset_ref)
            }
        }
    }

    async fn set_binary(
        &self,
        key: &Key,
        binary: &[u8],
        mut metadata: MetadataRecord,
    ) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        cancel_detached_run(self, key).await;
        let old = self.lookup_key_asset(key);
        let mut replaced: Option<AssetRef<E>> = None;
        if let Some(asset) = old {
            asset.cancel_for_replacement().await?;
            self.remove_key_asset(key).await;
            replaced = Some(asset);
        }
        let result = async {
            let final_status = match written_status(metadata.status) {
                Some(status) => status,
                None => written_status_with_recipe(
                    recipe_recomputes(
                        self.get_recipe_provider().as_ref(),
                        key,
                        self.try_get_envref()?,
                    )
                    .await?,
                ),
            };
            metadata.status = final_status;
            validate_required_metadata_fields(key, &metadata, self.try_envref()?.get_type_registry())?;
            add_soft_consistency_warnings(&mut metadata);
            metadata.set_updated_now();
            metadata.add_log_entry(LogEntry::info("Data set externally".to_string()));
            if final_status == Status::Expired {
                log_supplied_expiry_record(&mut metadata, key, "set_binary");
            }
            let dep_key = crate::metadata::DependencyKey::from(key);
            if final_status != Status::Volatile && final_status != Status::Error {
                metadata.version = Some(crate::metadata::Version::from_content(binary));
            }
            let store = self.try_envref()?.get_async_store();
            // `stored: false` on the supplied metadata (true unless the caller set it) skips this
            // write entirely — see `DefaultAssetManager::set_binary` for the same rule.
            if metadata.stored() {
                if final_status == Status::Error {
                    store.set(key, &[], &metadata.clone().into()).await?;
                } else {
                    store.set(key, binary, &metadata.clone().into()).await?;
                }
            }
            if matches!(
                final_status,
                Status::Ready | Status::Source | Status::Override
            ) {
                if let Some(version) = metadata.version {
                    self.publish_version(&dep_key, version).await;
                }
            }
            Ok(())
        }
        .await;
        if let Some(asset) = &replaced {
            // The replaced asset's last message, once the key holds its new value.
            asset.notify_removed().await;
        }
        if result.is_ok() {
            // Outside `key_mutation_lock`: two concurrent writes into one directory may each
            // list and register, and the last listing is the true current membership.
            drop(_mutation);
            self.refresh_listing_version(&key.parent()).await;
        }
        result
    }

    async fn set_state(&self, key: &Key, state: State<E::Value>) -> Result<(), Error> {
        let _mutation = self.key_mutation_lock.lock().await;
        cancel_detached_run(self, key).await;
        let old = self.lookup_key_asset(key);
        let mut replaced: Option<AssetRef<E>> = None;
        if let Some(asset) = old {
            asset.cancel_for_replacement().await?;
            self.remove_key_asset(key).await;
            replaced = Some(asset);
        }
        let result = async {
            let final_status = match written_status(state.metadata.status()) {
                Some(status) => status,
                None => written_status_with_recipe(
                    recipe_recomputes(
                        self.get_recipe_provider().as_ref(),
                        key,
                        self.try_get_envref()?,
                    )
                    .await?,
                ),
            };
            let mut metadata = state.metadata.as_ref().clone();
            metadata.set_status(final_status)?;
            validate_required_metadata_fields_enum(key, &metadata, self.try_envref()?.get_type_registry())?;
            add_soft_consistency_warnings_enum(&mut metadata)?;
            metadata.set_updated_now()?;
            metadata.add_log_entry(LogEntry::info("State set externally".to_string()))?;
            if final_status == Status::Expired {
                log_supplied_expiry(&mut metadata, key, "set_state");
            }
            let dep_key = crate::metadata::DependencyKey::from(key);
            if final_status != Status::Volatile && final_status != Status::Error {
                let version = match state.as_bytes() {
                    Ok(binary) => crate::metadata::Version::from_content(&binary),
                    // `new_unique`, not `from_time_now`: what is needed here is a *distinct* version
                    // per set, and a bare timestamp can repeat within one clock tick.
                    Err(_) => crate::metadata::Version::new_unique(),
                };
                metadata.set_version(Some(version))?;
            }
            let mut data = AssetData::new_ext(self.next_id(), key.into(), State::new(), Some(key.clone()), self.try_envref()?);
            data.data = Some(Arc::new(state.data_unchecked().as_ref().clone()));
            data.metadata = metadata.clone();
            data.status = final_status;
            data.binary = None;
            let asset = data.to_ref();
            assert!(self.try_insert_key_asset(key, asset.clone()).await);
            let store = self.try_envref()?.get_async_store();
            // `stored: false` on the supplied metadata (true unless the caller set it) skips this
            // write entirely — see `DefaultAssetManager::set_state` for the same rule.
            if metadata.stored() {
                if final_status == Status::Error {
                    store.set(key, &[], &metadata.clone().into()).await?;
                } else if let Ok(binary) = state.as_bytes() {
                    store.set(key, &binary, &metadata.clone().into()).await?;
                } else {
                    store.set_metadata(key, &metadata.clone().into()).await?;
                }
            }
            if matches!(
                final_status,
                Status::Ready | Status::Source | Status::Override
            ) {
                let version = metadata.version().unwrap_or(Version::unknown());
                if let Some(version) = metadata.version() {
                    self.publish_version(&dep_key, version).await;
                }
                let expired = self.dependency_manager.track_replacing_asset(&asset).await;
                self.expire_dependencies_result(expired, ExpiryCause::Updated { version })
                    .await;
            }
            Ok(())
        }
        .await;
        if let Some(asset) = &replaced {
            // The replaced asset's last message, once the key holds its new value.
            asset.notify_removed().await;
        }
        if result.is_ok() {
            // Outside `key_mutation_lock`: two concurrent writes into one directory may each
            // list and register, and the last listing is the true current membership.
            drop(_mutation);
            self.refresh_listing_version(&key.parent()).await;
        }
        result
    }

    // --- primitives ---

    fn eval_mode(&self) -> EvalMode {
        EvalMode::Inline
    }

    fn lookup_key_asset(&self, key: &Key) -> Option<AssetRef<E>> {
        let map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).cloned()
    }

    fn lookup_query_asset(&self, query: &Query) -> Option<AssetRef<E>> {
        match query.key() {
            Some(key) => self.lookup_key_asset(&key),
            None => {
                let map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
                map.get(query).cloned()
            }
        }
    }

    async fn remove_key_asset(&self, key: &Key) {
        let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(key);
    }

    async fn remove_key_asset_if(&self, key: &Key, asset_id: u64) -> bool {
        let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(key) {
            Some(existing) if existing.id() == asset_id => map.remove(key).is_some(),
            Some(_) | None => false,
        }
    }

    fn next_id_for_asset(&self) -> u64 {
        self.next_id()
    }

    fn get_envref(&self) -> EnvRef<E> {
        self.envref()
    }

    fn try_get_envref(&self) -> Result<EnvRef<E>, Error> {
        self.try_envref()
    }

    fn create_temporary_asset(&self) -> AssetRef<E> {
        AssetRef::new_temporary(self.envref())
    }

    fn start(&self) -> Result<(), Error> {
        let envref = self.try_envref()?;
        let cmr = envref.get_command_metadata_registry();
        let _changed = load_command_versions_sync(&self.dependency_manager, cmr);
        self.started
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn is_started(&self) -> bool {
        self.started.load(std::sync::atomic::Ordering::Acquire)
    }

    /// No monitor task in immediate mode — expiration is checked lazily on access.
    fn track_expiration(&self, _asset_ref: &AssetRef<E>, _expiration_time: &ExpirationTime) {}

    async fn remove_expired_from_maps(
        &self,
        asset_id: u64,
        query: Option<&Query>,
        key: Option<&Key>,
    ) -> bool {
        let mut removed = false;
        if let Some(query) = query {
            let mut map = self.query_assets.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(query) {
                if existing.id() == asset_id {
                    map.remove(query);
                    removed = true;
                }
            }
        }
        if !removed {
            if let Some(key) = key {
                let _mutation = self.key_mutation_lock.lock().await;
                let mut map = self.assets.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = map.get(key) {
                    if existing.id() == asset_id {
                        map.remove(key);
                        removed = true;
                    }
                }
            }
        }
        removed
    }
}

impl<E: Environment> DependencyManagerAccess<E> for ImmediateAssetManager<E> {
    fn dependency_manager(&self) -> &crate::dependencies::DependencyManager<E> {
        &self.dependency_manager
    }
}

impl<E: Environment> KeyMutationAccess for ImmediateAssetManager<E> {
    fn key_mutation_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.key_mutation_lock
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::type_system::{TypeInfo, TypeRegistry};

    /// The formatless read rule: a registered type with no data format is read as degraded, so
    /// its stored bytes are never handed to a decoder, while a type with formats still decodes.
    #[test]
    fn formatless_registered_type_is_read_as_degraded() -> Result<(), Error> {
        let mut registry = TypeRegistry::from_value_type::<Value>();
        registry.register(TypeInfo::new("test.Formatless"))?;
        let read = deserialize_stored_value::<SimpleEnvironment<Value>>(
            b"bytes written elsewhere",
            "test.Formatless",
            Some("pickle"),
            &registry,
        )?;
        assert!(read.is_none());
        assert!(degraded_reason("test.Formatless", &registry).contains("no data format"));
        assert!(degraded_reason("test.Unknown", &registry).contains("not registered"));

        let text = deserialize_stored_value::<SimpleEnvironment<Value>>(
            b"hello",
            "Text",
            Some("txt"),
            &registry,
        )?;
        assert_eq!(text.map(|v| v.try_into_string()).transpose()?, Some("hello".to_string()));
        Ok(())
    }

    use std::sync::Arc;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;

    use tokio::time::sleep;

    use super::*;
    use crate::command_metadata::CommandKey;
    use crate::context::{ImmediateEnvironment, SimpleEnvironment, SimpleEnvironmentWithPayload};
    use crate::metadata::{DependencyRecord, Metadata, MetadataRecord, Version};
    use crate::parse::{parse_key, parse_query};
    use crate::query::Key;
    use crate::store::{AsyncMemoryStore, AsyncStore};
    use crate::value::{Value, ValueInterface};

    /// T1 (`design/external-manager-replacement-surface`): only the statuses a write produces
    /// are installable, and an installed asset is finished and holds the state.
    #[tokio::test]
    async fn new_installed_accepts_only_written_statuses() -> Result<(), Error> {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let key = parse_key("data/x.txt")?;
        for status in [
            Status::Source,
            Status::Override,
            Status::Expired,
            Status::Error,
        ] {
            let asset = AssetRef::new_installed(
                1,
                key.clone(),
                State::new().with_data(Value::from("hi")),
                status,
                envref.clone(),
            )?;
            assert_eq!(asset.status().await, status);
            let metadata = asset.get_metadata().await?;
            assert_eq!(metadata.status(), status);
            // The key is projected into the metadata, as for every keyed asset.
            assert_eq!(metadata.key()?, Some(key.clone()));
        }
        for status in [
            Status::None,
            Status::Directory,
            Status::Recipe,
            Status::Submitted,
            Status::Dependencies,
            Status::Processing,
            Status::Partial,
            Status::Storing,
            Status::Ready,
            Status::Cancelled,
            Status::Volatile,
        ] {
            let error = match AssetRef::new_installed(
                2,
                key.clone(),
                State::new(),
                status,
                envref.clone(),
            ) {
                Ok(_) => panic!("{status:?} must be refused"),
                Err(e) => e,
            };
            assert_eq!(error.error_type, ErrorType::General);
            assert!(error.message.contains(&format!("{status:?}")), "{}", error.message);
        }
        Ok(())
    }

    struct FailingSetStore;

    /// T7: a configuration failure while persisting is a failure, not "cannot be serialized".
    #[test]
    fn configuration_error_is_not_persisted() {
        let error = Error::configuration_error("bucket is missing".to_string());
        assert!(matches!(
            AssetRef::<SimpleEnvironment<Value>>::classify_persistence_error(&error),
            PersistenceStatus::NotPersisted
        ));
    }

    #[async_trait]
    impl AsyncStore for FailingSetStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            Err(Error::key_not_found(key))
        }

        async fn set(&self, key: &Key, _data: &[u8], _metadata: &Metadata) -> Result<(), Error> {
            Err(Error::key_write_error(
                key,
                "FailingSetStore",
                "intentional store set failure",
            ))
        }

        async fn set_metadata(&self, _key: &Key, _metadata: &Metadata) -> Result<(), Error> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct CountingMetadataStore {
        metadata_writes: Arc<AtomicUsize>,
        last_metadata: Arc<StdMutex<Option<Metadata>>>,
    }

    #[async_trait]
    impl AsyncStore for CountingMetadataStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            Err(Error::key_not_found(key))
        }

        async fn set(&self, _key: &Key, _data: &[u8], _metadata: &Metadata) -> Result<(), Error> {
            Ok(())
        }

        async fn set_metadata(&self, _key: &Key, metadata: &Metadata) -> Result<(), Error> {
            self.metadata_writes.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut lock) = self.last_metadata.lock() {
                *lock = Some(metadata.clone());
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_metadata_save_is_throttled_and_coalesced() {
        let key = parse_key("metadata-throttle.txt").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let store = CountingMetadataStore::default();
        env.with_async_store(Box::new(store.clone()));
        let envref = env.to_ref();

        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(9999, key.clone().into(), Some(key.clone()), envref.clone());

        for i in 0..8 {
            asset_data
                .metadata
                .add_log_entry(LogEntry::info(format!("log-entry-{i}")))
                .unwrap();
            asset_data.save_metadata_to_store().await.unwrap();
        }

        sleep(Duration::from_millis(300)).await;

        let writes = store.metadata_writes.load(Ordering::SeqCst);
        assert!(writes >= 1, "expected at least one metadata save");
        assert!(
            writes < 8,
            "expected coalesced writes, got {writes} for 8 save requests"
        );
    }

    #[tokio::test]
    async fn test_asset_data_basics() {
        let dummy_env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = parse_key("test.txt").unwrap();
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, key.clone().into(), Some(key.clone()), dummy_env.to_ref());
        let state = asset_data.poll_state();
        assert!(state.is_none());
        let bin = asset_data.poll_binary();
        assert!(bin.is_none());
    }

    #[tokio::test]
    async fn test_weak_asset_ref_upgrade() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = parse_key("test/weak_upgrade.txt").unwrap();
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(43210, key.clone().into(), Some(key.clone()), env.to_ref()).to_ref();

        let weak = asset.downgrade();
        assert_eq!(weak.id(), asset.id());
        let upgraded = weak
            .upgrade()
            .expect("weak reference should upgrade while strong ref exists");
        assert_eq!(upgraded.id(), asset.id());
    }

    #[tokio::test]
    async fn test_weak_asset_ref_upgrade_after_drop_returns_none() {
        let weak = {
            let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
            let key = parse_key("test/weak_drop.txt").unwrap();
            let asset = AssetData::<SimpleEnvironment<Value>>::new(43211, key.clone().into(), Some(key.clone()), env.to_ref())
                .to_ref();
            let weak = asset.downgrade();
            assert!(weak.upgrade().is_some());
            weak
        };

        assert!(weak.upgrade().is_none());
    }

    #[tokio::test]
    async fn test_asset_loading() {
        let key = parse_key("test.txt").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.get_async_store()
            .set(
                &key,
                b"Hello, world!",
                &Metadata::MetadataRecord(
                    MetadataRecord::new()
                        .with_key(key.clone())
                        .with_type_identifier("Text".to_owned())
                        .with_status(Status::Source)
                        .clone(),
                ),
            )
            .await
            .unwrap();

        let envref = env.to_ref();

        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, key.clone().into(), Some(key.clone()), envref.clone());

        let state = asset_data.poll_state();
        assert!(state.is_none());
        let bin = asset_data.poll_binary();
        assert!(bin.is_none());
        asset_data.try_fast_track().await.unwrap();
        let state = asset_data.poll_state();
        assert!(state.is_some());
        let bin = asset_data.poll_binary();
        assert!(bin.is_some());
        assert_eq!(bin.unwrap().0.as_ref(), b"Hello, world!");
        assert_eq!(state.unwrap().try_into_string().unwrap(), "Hello, world!");
    }

    #[tokio::test]
    async fn test_asset_loading_skips_non_ready_source_override_statuses() {
        let key = parse_key("test_non_ready.txt").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.get_async_store()
            .set(
                &key,
                b"queued payload",
                &Metadata::MetadataRecord(
                    MetadataRecord::new()
                        .with_key(key.clone())
                        .with_type_identifier("Text".to_owned())
                        .with_status(Status::Submitted)
                        .clone(),
                ),
            )
            .await
            .unwrap();

        let envref = env.to_ref();
        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1235, key.clone().into(), Some(key.clone()), envref.clone());

        assert!(!asset_data.try_fast_track().await.unwrap());
        assert!(asset_data.poll_state().is_none());
        assert!(asset_data.poll_binary().is_none());
        assert_eq!(asset_data.status, Status::None);
    }

    #[tokio::test]
    async fn test_asset_loading_binary_type_uses_raw_bytes() {
        let key = parse_key("test_binary_payload.bin").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let raw = vec![0, 159, 146, 150, 255];
        env.get_async_store()
            .set(&key, &raw, &{
                let mut metadata = MetadataRecord::new();
                metadata.with_key(key.clone());
                metadata.with_type_identifier("Bytes".to_owned());
                // Intentionally inconsistent with bytes type to assert from_bytes path.
                metadata.data_format = Some("txt".to_owned());
                metadata.with_status(Status::Override);
                Metadata::MetadataRecord(metadata)
            })
            .await
            .unwrap();

        let envref = env.to_ref();
        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1236, key.clone().into(), Some(key.clone()), envref.clone());

        assert!(asset_data.try_fast_track().await.unwrap());
        let state = asset_data.poll_state().expect("state must be available");
        assert_eq!(state.data_unchecked().try_into_bytes().unwrap(), raw);
    }

    /// Stores `bytes` at `key` with the given type identifier and data format, status `Source`.
    async fn store_undeclared_format_record(
        env: &SimpleEnvironment<Value>,
        key: &Key,
        bytes: &[u8],
        type_identifier: &str,
        data_format: Option<&str>,
    ) {
        env.get_async_store()
            .set(key, bytes, &{
                let mut metadata = MetadataRecord::new();
                metadata.with_key(key.clone());
                metadata.with_type_identifier(type_identifier.to_owned());
                metadata.data_format = data_format.map(str::to_owned);
                metadata.with_status(Status::Source);
                Metadata::MetadataRecord(metadata)
            })
            .await
            .unwrap();
    }

    async fn fast_track_value(env: SimpleEnvironment<Value>, key: &Key) -> Value {
        let envref = env.to_ref();
        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1240, key.clone().into(), Some(key.clone()), envref.clone());
        assert!(asset_data.try_fast_track().await.unwrap());
        let state = asset_data.poll_state().expect("state must be available");
        state.data_unchecked().as_ref().clone()
    }

    #[tokio::test]
    async fn fast_track_reads_an_undeclared_format_as_the_type_default() {
        let key = parse_key("counter").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        store_undeclared_format_record(&env, &key, b"42", "I64", None).await;
        let stored = env.get_async_store().get_metadata(&key).await.unwrap();
        assert_eq!(stored.declared_data_format(), None, "the extensionless key seeds no format");
        // The number, not the bytes "42". Its variant (`I32`) is the separate JSON
        // discrimination defect `CORE-VALUE-JSON-READ-IGNORES-STRUCTURED-IDENTIFIERS`.
        assert_eq!(fast_track_value(env, &key).await.try_into_i64().unwrap(), 42);
    }

    #[tokio::test]
    async fn fast_track_reads_undeclared_text_as_text() {
        let key = parse_key("note").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        store_undeclared_format_record(&env, &key, b"hello", "Text", None).await;
        assert_eq!(fast_track_value(env, &key).await, Value::from("hello"));
    }

    #[tokio::test]
    async fn get_any_status_reads_an_undeclared_format_as_the_type_default() {
        let key = parse_key("counter").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        store_undeclared_format_record(&env, &key, b"42", "I64", None).await;
        let envref = env.to_ref();
        let state = envref
            .get_asset_manager()
            .get_any_status(&key)
            .await
            .unwrap()
            .expect("the stored value must be recovered");
        assert_eq!(state.data_unchecked().try_into_i64().unwrap(), 42);
    }

    #[test]
    fn legacy_metadata_reads_in_its_filename_extension() {
        // Legacy metadata always derived its format from the filename; that is kept.
        let legacy = Metadata::LegacyMetadata(serde_json::json!({
            "type_identifier": "Text",
            "filename": "note.json"
        }));
        assert_eq!(stored_declared_data_format(&legacy).as_deref(), Some("json"));
        let declared = Metadata::LegacyMetadata(serde_json::json!({
            "type_identifier": "Text",
            "filename": "note.json",
            "data_format": "txt"
        }));
        assert_eq!(stored_declared_data_format(&declared).as_deref(), Some("txt"));
        let bare = Metadata::LegacyMetadata(serde_json::json!({"type_identifier": "Text"}));
        assert_eq!(stored_declared_data_format(&bare), None);
        // A record's undeclared format stays undeclared, whatever its filename.
        let mut record = MetadataRecord::new();
        record.with_filename("note.json".to_owned());
        record.data_format = None;
        assert_eq!(stored_declared_data_format(&Metadata::MetadataRecord(record)), None);
    }

    #[tokio::test]
    async fn stored_value_without_type_or_format_stays_bytes() {
        // No type identifier and no format: a raw file, read as bytes as before.
        let key = parse_key("blob").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        store_undeclared_format_record(&env, &key, b"42", "", None).await;
        assert_eq!(
            fast_track_value(env, &key).await.try_into_bytes().unwrap(),
            b"42".to_vec()
        );

        // A declared format still wins over the type's default.
        let key = parse_key("counter").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        store_undeclared_format_record(&env, &key, b"42", "I64", Some("txt")).await;
        assert_eq!(fast_track_value(env, &key).await, Value::from(42i64));
    }

    #[tokio::test]
    async fn test_asset_loading_corrupted_ready_payload_returns_false_and_clears() {
        let key = parse_key("test_corrupted_ready.json").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.get_async_store()
            .set(&key, b"not valid json", &{
                let mut metadata = MetadataRecord::new();
                metadata.with_key(key.clone());
                metadata.with_type_identifier("Text".to_owned());
                metadata.data_format = Some("json".to_owned());
                metadata.with_status(Status::Ready);
                Metadata::MetadataRecord(metadata)
            })
            .await
            .unwrap();

        let envref = env.to_ref();
        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1237, key.clone().into(), Some(key.clone()), envref.clone());

        assert!(!asset_data.try_fast_track().await.unwrap());
        assert!(asset_data.poll_state().is_none());
        assert!(asset_data.poll_binary().is_none());
        assert_eq!(asset_data.status, Status::None);
    }

    #[tokio::test]
    async fn test_asset_evaluate_and_store() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();

        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());

        let state = asset_data.poll_state();
        assert!(state.is_none());
        let bin = asset_data.poll_binary();
        assert!(bin.is_none());
        asset_data.try_fast_track().await.unwrap();
        let assetref = asset_data.to_ref();
        let state = assetref.poll_state().await;
        assert!(state.is_none());
        let bin = assetref.poll_binary().await;
        assert!(bin.is_none());
        assetref.evaluate(None).await.unwrap();

        let state = assetref.poll_state().await;
        assert!(state.is_some());
        assert_eq!(state.unwrap().try_into_string().unwrap(), "Hello, world!");
    }

    #[tokio::test]
    async fn test_asset_run() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();

        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());

        let assetref = asset_data.to_ref();
        assetref.run(None).await.unwrap();

        let state = assetref.poll_state().await;
        assert!(state.is_some());
        assert_eq!(state.unwrap().try_into_string().unwrap(), "Hello, world!");
    }

    #[tokio::test]
    async fn test_asset_run_handles_dependencies_status() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(2234, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();
        {
            let mut lock = assetref.data.write().await;
            lock.status = Status::Dependencies;
            lock.metadata.set_status(Status::Dependencies).unwrap();
        }

        assetref.run(None).await.unwrap();
        assert_eq!(assetref.status().await, Status::Ready);
    }

    #[tokio::test]
    async fn test_dependencies_status_has_no_data() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        // Kept: the asset holds its environment weakly.
        let envref = env.to_ref();
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            2236,
            parse_query("test").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        {
            let mut lock = asset.data.write().await;
            lock.data = Some(Arc::new(Value::from("hidden while waiting")));
            lock.set_status(Status::Dependencies).unwrap();
        }

        assert_eq!(asset.status().await, Status::Dependencies);
        assert!(asset.poll_state().await.is_none());
    }

    #[tokio::test]
    async fn test_context_add_dependency_does_not_downgrade_known_version_to_unknown() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        // Kept: the asset holds its environment weakly.
        let envref = env.to_ref();
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            2237,
            parse_query("test").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let context = asset.create_context().await;
        let dep_key = DependencyKey::new("-R/dep.txt");

        context
            .add_dependency(DependencyRecord::new(dep_key.clone(), Version::new(42)))
            .await;
        context
            .add_dependency(DependencyRecord::new(dep_key.clone(), Version::unknown()))
            .await;

        let deps = context.take_pending_dependencies().await;
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].key, dep_key);
        assert_eq!(deps[0].version, Version::new(42));
    }

    #[tokio::test]
    async fn test_record_dependency_on_asset_does_not_downgrade_known_metadata_version_to_unknown()
    {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let parent_key = parse_key("parent.txt").unwrap();
        let dep_key = parse_key("dep.txt").unwrap();
        let parent =
            AssetData::<SimpleEnvironment<Value>>::new(2238, parent_key.clone().into(), Some(parent_key.clone()), envref.clone())
                .to_ref();
        let dependency =
            AssetData::<SimpleEnvironment<Value>>::new(2239, dep_key.clone().into(), Some(dep_key.clone()), envref.clone())
                .to_ref();
        let dependency_record_key = DependencyKey::from(&dep_key);

        {
            let mut lock = parent.data.write().await;
            lock.metadata
                .add_dependency(DependencyRecord::new(
                    dependency_record_key.clone(),
                    Version::new(42),
                ))
                .unwrap();
        }

        parent
            .record_dependency_on_asset(&dependency)
            .await
            .unwrap();

        let metadata = parent.get_metadata().await.unwrap();
        let deps = metadata.get_dependencies();
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].key, dependency_record_key);
        assert_eq!(deps[0].version, Version::new(42));
    }

    /// Two assets holding the same key are one dependency-graph node, so the hand-off from a
    /// delegating asset to the key's registered owner records nothing at all.
    ///
    /// Before `ASSET-KEYED-DELEGATION-ALWAYS-CYCLES` was fixed, this call returned
    /// `Error::dependency_cycle` — `would_create_cycle` was asked about a self-edge and answered
    /// correctly — so the `unwrap()` below is itself the regression assertion.
    #[tokio::test]
    async fn record_dependency_on_asset_skips_same_node_hand_off() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let key = parse_key("shared.txt").unwrap();
        let delegating =
            AssetData::<SimpleEnvironment<Value>>::new(2240, key.clone().into(), Some(key.clone()), envref.clone())
                .to_ref();
        let owner =
            AssetData::<SimpleEnvironment<Value>>::new(2241, key.clone().into(), Some(key.clone()), envref.clone())
                .to_ref();

        delegating.record_dependency_on_asset(&owner).await.unwrap();

        let metadata = delegating.get_metadata().await.unwrap();
        assert!(
            metadata.get_dependencies().is_empty(),
            "a self-record would replay as a self-edge through load_from_records on reload"
        );

        // No graph edge either. `expire_dependents` excludes the root, so a self-edge would show
        // up as the key expiring itself — which is what a fix that only skipped the cycle check,
        // while still offering the edge, would produce.
        let manager = envref.get_asset_manager();
        let expired = manager
            .dependency_manager()
            .expire_dependents(&DependencyKey::from(&key))
            .await;
        assert!(
            expired.keys.is_empty(),
            "the hand-off must not add a self-edge to the dependency graph"
        );
    }

    /// The hand-off exemption survives provider resolution replacing the owner's recipe.
    ///
    /// `AssetData::recipe` is mutable — `evaluate_recipe` overwrites it with the recipe the
    /// provider resolved (which is why `bound_key_candidate` exists). When that recipe is a pure
    /// *key alias* the owner's `recipe.key()` becomes the alias target, so a recipe-derived
    /// same-node test would miss the hand-off and record `K -> L` carrying the owner's version —
    /// a version for `K` — which `DependencyManager::add_dependency` can read as staleness on
    /// `L` and expire `K` for.
    #[tokio::test]
    async fn record_dependency_on_asset_hand_off_survives_owner_recipe_resolution() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let key = parse_key("alias.txt").unwrap();
        let alias_target = parse_key("source/data.txt").unwrap();

        let delegating =
            AssetData::<SimpleEnvironment<Value>>::new(2244, key.clone().into(), Some(key.clone()), envref.clone())
                .to_ref();
        let owner =
            AssetData::<SimpleEnvironment<Value>>::new(2245, key.clone().into(), Some(key.clone()), envref.clone())
                .to_ref();

        // What provider resolution does to the owner: the recipe is replaced, the `query` it was
        // constructed from is not.
        {
            let mut lock = owner.data.write().await;
            lock.recipe = alias_target.clone().into();
        }
        assert_eq!(
            owner.bound_key_candidate().await,
            Some(key.clone()),
            "precondition: the owner's constructed identity is still the delegated key"
        );

        delegating.record_dependency_on_asset(&owner).await.unwrap();

        let metadata = delegating.get_metadata().await.unwrap();
        assert!(
            metadata.get_dependencies().is_empty(),
            "still one node: the owner's resolved recipe is not its identity"
        );
    }

    /// The complement of the hand-off exemption: a genuinely different key is still recorded.
    /// Without this, a guard that returned early unconditionally would look correct.
    #[tokio::test]
    async fn record_dependency_on_asset_records_distinct_key() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let parent_key = parse_key("parent.txt").unwrap();
        let dep_key = parse_key("dep.txt").unwrap();
        let parent =
            AssetData::<SimpleEnvironment<Value>>::new(2242, parent_key.clone().into(), Some(parent_key.clone()), envref.clone())
                .to_ref();
        let dependency =
            AssetData::<SimpleEnvironment<Value>>::new(2243, dep_key.clone().into(), Some(dep_key.clone()), envref.clone())
                .to_ref();

        parent
            .record_dependency_on_asset(&dependency)
            .await
            .unwrap();

        let metadata = parent.get_metadata().await.unwrap();
        let deps = metadata.get_dependencies();
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].key, DependencyKey::from(&dep_key));
    }

    #[tokio::test]
    async fn test_asset_run_immediately_handles_dependencies_status() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(2235, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();
        {
            let mut lock = assetref.data.write().await;
            lock.status = Status::Dependencies;
            lock.metadata.set_status(Status::Dependencies).unwrap();
        }

        assetref.run(None).await.unwrap();
        assert_eq!(assetref.status().await, Status::Ready);
    }

    /// A metadata snapshot the service loop queued during the run (status `Processing`) must not
    /// land in the store after the value and its final metadata were written.
    #[tokio::test(flavor = "current_thread")]
    async fn test_queued_run_metadata_does_not_overwrite_the_stored_value() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.command_registry
            .register_async_command(CommandKey::new_name("logs"), |_, _, context| {
                Box::pin(async move {
                    // The first snapshot is written at once and starts the saver's debounce
                    // interval; the second is held back by it until after the value is stored.
                    context.info("first in-run log")?;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    context.info("second in-run log")?;
                    Ok(Value::from("value"))
                })
            })
            .unwrap();
        env.with_async_store(Box::new(crate::store::AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let key = parse_key("logged.txt").unwrap();
        let mut asset_data = AssetData::<SimpleEnvironment<Value>>::new(
            9801,
            parse_query("logs").unwrap().into(),
            Some(key.clone()),
            envref.clone(),
        );
        asset_data.save_in_background = false;
        let asset = asset_data.to_ref();
        asset.run(None).await.unwrap();
        assert_eq!(asset.status().await, Status::Ready);
        // Longer than the saver's debounce interval, so a queued snapshot would have landed.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (_bytes, stored) = envref.get_async_store().get(&key).await.unwrap();
        assert_eq!(stored.status(), Status::Ready);
    }

    /// An error-level entry that reaches the asset only through its service channel, with no
    /// interpreter step to notice it, still fails the run: the outcome is settled after the loop
    /// has drained (`CONTEXT-ERROR-OUTCOME-DEPENDS-ON-SCHEDULING`). Both harnesses.
    #[tokio::test]
    async fn test_drained_error_entry_fails_a_computed_value() {
        for inline in [false, true] {
            let query = parse_query("test").unwrap();
            let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
            let envref = env.to_ref();
            let asset_data =
                AssetData::<SimpleEnvironment<Value>>::new(2240, query.into(), None, envref.clone());
            let assetref = asset_data.to_ref();
            let sender = assetref.service_sender().await;
            let compute = async move {
                sender
                    .send(AssetServiceMessage::LogMessage(LogEntry::error(
                        "logged through the channel".to_string(),
                    )))
                    .unwrap();
                sender
                    .send(AssetServiceMessage::LogMessage(LogEntry::info("later".to_string())))
                    .unwrap();
                Ok(RecipeEvaluation {
                    value: Arc::new(Value::from("value")),
                    dependencies: Vec::new(),
                    origin: ValueOrigin::Computed,
                })
            };
            if inline {
                assetref.run_with_future_inline(compute).await.unwrap_err();
            } else {
                assetref.run_with_future(compute).await.unwrap_err();
            }
            assert_eq!(assetref.status().await, Status::Error, "inline: {inline}");
            let error = match assetref.get().await.and_then(|state| state.value_state()) {
                Ok(_) => panic!("expected a failure, inline: {inline}"),
                Err(e) => e,
            };
            assert_eq!(error.error_type, ErrorType::ExecutionError, "inline: {inline}");
            assert_eq!(error.message, "logged through the channel", "inline: {inline}");
        }
    }

    #[tokio::test]
    async fn test_late_progress_messages_are_ignored_after_finish() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(4321, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();

        assetref.run(None).await.unwrap();

        let metadata_before = assetref.get_metadata().await.unwrap();
        assert!(metadata_before.primary_progress().is_off());

        let psm_asset = assetref.clone();
        let psm = tokio::spawn(async move { psm_asset.process_service_messages().await });
        let sender = assetref.service_sender().await;
        sender
            .send(AssetServiceMessage::UpdatePrimaryProgress(
                ProgressEntry::tick("late progress".to_string()),
            ))
            .unwrap();
        sender.send(AssetServiceMessage::JobFinishing).unwrap();
        psm.await.unwrap().unwrap();

        let metadata_after = assetref.get_metadata().await.unwrap();
        assert!(metadata_after.primary_progress().is_off());
        assert_ne!(metadata_after.primary_progress().message, "late progress");
    }

    #[tokio::test]
    async fn test_asset_get_state() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();

        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());

        let assetref = asset_data.to_ref();
        assert!(assetref.poll_state().await.is_none());

        let handle = tokio::spawn({
            let assetref = assetref.clone();
            async move { assetref.get().await }
        });
        eprintln!("Waiting for asset to run");
        assetref.run(None).await.unwrap();
        eprintln!("run completed");

        let result = handle.await.unwrap().unwrap().try_into_string().unwrap();
        assert_eq!(result, "Hello, world!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hello, world!");
    }

    #[tokio::test]
    async fn test_asset_storage() {
        let query = parse_query("test/test.txt").unwrap();
        let mut recipe: Recipe = query.into();
        recipe.cwd = Some("a/b".to_owned());
        let store_key = recipe.store_to_key().unwrap().unwrap();
        assert_eq!(store_key.to_string(), "a/b/test.txt");

        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();

        // Keyed: in production an asset for this recipe is created by `get_resource_asset(key)`,
        // which records the key. Only a keyed asset is written to the store.
        let mut asset_data = AssetData::<SimpleEnvironment<Value>>::new(
            1234,
            recipe,
            Some(store_key.clone()),
            envref.clone(),
        );
        asset_data.save_in_background = false; // Save synchronously for the test

        let assetref = asset_data.to_ref();

        assetref.run(None).await.unwrap();

        let result = assetref.get().await.unwrap().try_into_string().unwrap();
        assert_eq!(result, "Hello, world!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hello, world!");

        let store = envref.get_async_store();
        let contains = store.contains(&store_key).await.unwrap();
        eprintln!("store_key: {}", store_key);
        eprintln!("Store keys: {:?}", store.keys().await.unwrap());
        assert!(contains);
        let (data, _metadata) = store.get(&store_key).await.unwrap();
        assert_eq!(data, b"Hello, world!");
    }

    #[tokio::test]
    async fn test_asset_manager_get_state() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let assetref = envref.get_asset_manager().get_asset(&query).await.unwrap();

        let result = assetref.get().await.unwrap().try_into_string().unwrap();
        assert_eq!(result, "Hello, world!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hello, world!");
    }

    #[tokio::test]
    async fn test_apply() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |s, _, _| {
                let txt = s.try_into_string()?;
                Ok(Value::from(format!("Hello, {txt}!")))
            })
            .expect("register_command failed");

        let envref = env.to_ref();
        let assetref = envref
            .get_asset_manager()
            .apply(query.into(), State::new().with_data("WORLD".into()), None)
            .await
            .unwrap();

        let result = assetref.get().await.unwrap().try_into_string().unwrap();
        assert_eq!(result, "Hello, WORLD!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hello, WORLD!");
    }

    #[tokio::test]
    // Exercises the deprecated forwarding shim on purpose: `apply_immediately` must keep working
    // for an out-of-tree implementor until it is removed.
    #[allow(deprecated)]
    async fn test_apply_immediately() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |s, _, _| {
                let txt = s.try_into_string()?;
                Ok(Value::from(format!("Hello, {txt}!")))
            })
            .expect("register_command failed");

        let envref = env.to_ref();
        let assetref = envref
            .get_asset_manager()
            .apply_immediately(query.into(), State::new().with_data("WORLD".into()), None)
            .await
            .unwrap();

        let result = assetref
            .poll_state()
            .await
            .unwrap()
            .try_into_string()
            .unwrap();
        assert_eq!(result, "Hello, WORLD!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hello, WORLD!");
    }

    #[tokio::test]
    async fn test_recipe_yaml_title_and_description_reach_asset_metadata() {
        use crate::command_metadata::CommandKey;
        use crate::context::{Environment, SimpleEnvironment};
        use crate::metadata::Metadata;
        use crate::parse::parse_key;
        use crate::recipes::DefaultRecipeProvider;
        use crate::store::{AsyncMemoryStore, AsyncStore};
        use crate::value::Value;

        // Specify the recipe exactly as a user would in recipes.yaml.
        let yaml_content = r#"
recipes:
  - query: hello/hello.txt
    title: Test Hello Recipe
    description: A hello recipe
"#;

        // 3. Set it into memory store under key test/recipes.yaml
        let recipes_key = parse_key("test/recipes.yaml").unwrap();
        let metadata = Metadata::new();
        let memory_store = AsyncMemoryStore::new(&parse_key("").unwrap());
        memory_store
            .set(&recipes_key, yaml_content.as_bytes(), &metadata)
            .await
            .unwrap();

        // 4. Set the memory store in environment wrapped as AsyncStore
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(memory_store));

        // 5. Set DefaultAssetProvider as the asset provider for env
        env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));

        // 6. Register a command hello returning "Hello, world!"
        let key = CommandKey::new_name("hello");
        env.command_registry
            .register_command(key.clone(), |_, _, _| {
                std::thread::sleep(Duration::from_millis(1000));
                Ok(Value::from("Hello, world!"))
            })
            .expect("register_command failed");

        // 7. Evaluate a query "-R/test/hello.txt"
        let envref = env.to_ref();
        let asset1 = envref.evaluate("-R/test/hello.txt").await.unwrap();
        let asset2 = envref.evaluate("-R/test/hello.txt").await.unwrap();
        let state1 = asset1.get().await.expect("Failed to get asset state");

        // 8. Check the result
        let value = state1.try_into_string().unwrap();
        assert_eq!(value, "Hello, world!");
        assert!(!state1.is_error().unwrap());
        let asset_metadata = asset1.get_metadata().await.unwrap();
        assert_eq!(asset_metadata.title(), "Test Hello Recipe");
        assert_eq!(asset_metadata.description(), "A hello recipe");

        // 9. Check the result again to ensure caching works
        let state2 = asset2.get().await.expect("Failed to get asset state");
        let value = state2.try_into_string().unwrap();
        assert_eq!(value, "Hello, world!");
        assert!(!state2.is_error().unwrap());
    }

    fn bare_asset_data() -> AssetData<SimpleEnvironment<Value>> {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        AssetData::new(1, Recipe::default(), None, env.to_ref())
    }

    #[tokio::test]
    async fn command_description_fields_refuse_legacy_metadata() {
        let mut data = bare_asset_data();
        data.metadata = Metadata::LegacyMetadata(serde_json::json!({}));
        let assetref = data.to_ref();
        let err = assetref
            .set_description_fields_from_command(Some("t".to_owned()), None)
            .await
            .unwrap_err();
        assert_eq!(err.error_type, ErrorType::NotSupported);
    }

    #[tokio::test]
    async fn command_description_fields_are_kept_when_the_recipe_set_them() {
        let mut data = bare_asset_data();
        data.metadata = Metadata::LegacyMetadata(serde_json::json!({}));
        data.recipe_sets_title = true;
        data.recipe_sets_description = true;
        let assetref = data.to_ref();
        assetref
            .set_description_fields_from_command(Some("t".to_owned()), Some("d".to_owned()))
            .await
            .unwrap();
        assert!(matches!(
            assetref.data.read().await.metadata,
            Metadata::LegacyMetadata(_)
        ));
    }

    #[tokio::test]
    async fn reset_clears_recipe_description_flags() {
        let mut data = bare_asset_data();
        data.recipe_sets_title = true;
        data.recipe_sets_description = true;
        data.reset();
        assert!(!data.recipe_sets_title);
        assert!(!data.recipe_sets_description);
    }

    #[tokio::test]
    // As above: the deprecated shim must still carry a payload.
    #[allow(deprecated)]
    async fn test_apply_immediately_with_payload() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironmentWithPayload<Value, String> =
            SimpleEnvironmentWithPayload::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |s, _arg, context| {
                let txt = s.try_into_string()?;
                let payload = context.get_payload_clone().unwrap();
                Ok(Value::from(format!("{payload}, {txt}!")))
            })
            .expect("register_command failed");

        let envref = env.to_ref();
        let assetref = envref
            .get_asset_manager()
            .apply_immediately(
                query.into(),
                State::new().with_data("WORLD".into()),
                Some("Hi".to_owned()),
            )
            .await
            .unwrap();

        let result = assetref
            .poll_state()
            .await
            .unwrap()
            .try_into_string()
            .unwrap();
        assert_eq!(result, "Hi, WORLD!");
        assert_eq!(assetref.status().await, Status::Ready);
        assert!(assetref.poll_state().await.is_some());

        let (b, _) = assetref.get_binary().await.unwrap();
        assert_eq!(b.as_ref(), b"Hi, WORLD!");
    }

    #[tokio::test]
    async fn test_asset_log() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, ctx| {
                eprintln!("HELLO from test");
                ctx.info("Hello from test")?;
                Ok(Value::from("Hello, world!"))
            })
            .expect("register_command failed");

        let envref = env.to_ref();
        let assetref = envref.get_asset_manager().get_asset(&query).await.unwrap();

        let result = assetref.get().await.unwrap().try_into_string().unwrap();
        let metadata = assetref.get().await.unwrap().metadata;
        assert_eq!(result, "Hello, world!");
        assert_eq!(assetref.status().await, Status::Ready);
        if let Metadata::MetadataRecord(meta) = &*metadata {
            let log_entry = meta
                .log
                .iter()
                .find(|entry| entry.message == "Hello from test");
            assert!(log_entry.is_some());
        } else {
            panic!("Expected MetadataRecord");
        }
    }

    // ============ JobQueue Tests ============

    #[tokio::test]
    async fn test_jobqueue_new() {
        let queue = JobQueue::<SimpleEnvironment<Value>>::new(4);
        assert_eq!(queue.capacity, 4);
        assert_eq!(queue.running_count(), 0);
        assert_eq!(queue.queued_jobs_count().await, 0);
    }

    // ============ RunClaim / try_claim_for_run Tests ============

    #[tokio::test]
    async fn test_try_claim_for_run_unique_under_race() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(1, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Submitted).await.unwrap();

        let (a, b) = tokio::join!(
            asset.try_claim_for_run(&queue),
            asset.try_claim_for_run(&queue)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_ne!(a.is_some(), b.is_some(), "exactly one claimer should win");
        assert_eq!(asset.status().await, Status::Processing);
        // Disarm the winner so no Drop repair fires.
        if let Some(c) = a {
            c.complete();
        }
        if let Some(c) = b {
            c.complete();
        }
    }

    #[tokio::test]
    async fn test_try_claim_for_run_none_when_finished_or_processing() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(2, query.into(), None, envref.clone()).to_ref();

        asset.set_status(Status::Ready).await.unwrap();
        assert!(asset.try_claim_for_run(&queue).await.unwrap().is_none());
        asset.set_status(Status::Processing).await.unwrap();
        assert!(asset.try_claim_for_run(&queue).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_runclaim_complete_disarms() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(3, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Submitted).await.unwrap();

        let claim = asset
            .try_claim_for_run(&queue)
            .await
            .unwrap()
            .expect("should claim");
        assert_eq!(asset.status().await, Status::Processing);
        claim.complete();
        // No repair task: status stays Processing.
        tokio::task::yield_now().await;
        assert_eq!(asset.status().await, Status::Processing);
    }

    #[tokio::test]
    async fn test_runclaim_drop_reparks_when_armed() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        // Capacity 0 so the repair's submit re-parks as Submitted without spawning run().
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(0));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(4, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Submitted).await.unwrap();

        {
            let _claim = asset
                .try_claim_for_run(&queue)
                .await
                .unwrap()
                .expect("should claim");
            assert_eq!(asset.status().await, Status::Processing);
            // `_claim` drops here (still armed) → spawns the repair task.
        }

        let repaired = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if asset.status().await == Status::Submitted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(
            repaired.is_ok(),
            "armed Drop should re-park the asset as Submitted"
        );
    }

    /// `Status::Dependencies` is an active state (a live runner parked awaiting a child),
    /// so it must NOT be claimable — otherwise a second waiter would re-run the asset,
    /// breaking execute-once. (PR #6 review, comment 1.)
    #[tokio::test]
    async fn test_try_claim_for_run_none_when_dependencies() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(30, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Dependencies).await.unwrap();
        assert!(
            asset.try_claim_for_run(&queue).await.unwrap().is_none(),
            "an asset parked in Dependencies must not be claimable"
        );
        assert_eq!(asset.status().await, Status::Dependencies);
    }

    /// A runner dropped while parked in `Dependencies` (its claim still armed) must be
    /// recovered: the Drop repair re-parks the asset as `Submitted`. (PR #6 review, comment 1.)
    #[tokio::test]
    async fn test_runclaim_drop_reparks_from_dependencies() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        // Capacity 0 so the repair's submit re-parks as Submitted without spawning run().
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(0));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(31, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Submitted).await.unwrap();

        {
            let _claim = asset
                .try_claim_for_run(&queue)
                .await
                .unwrap()
                .expect("should claim");
            // Runner parks on a child dependency.
            asset.set_status(Status::Dependencies).await.unwrap();
            // `_claim` drops here (still armed) while status is Dependencies.
        }

        let repaired = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if asset.status().await == Status::Submitted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(
            repaired.is_ok(),
            "armed Drop should re-park a Dependencies-parked asset as Submitted"
        );
    }

    /// The inline claim's repair must cover `Dependencies` exactly as the queued one does.
    ///
    /// An inline runner parks its asset in `Dependencies` while awaiting a child (the default
    /// `wait_for_dependency` does this on every manager, queue or no queue). If that future is
    /// then dropped, the status is left behind by a runner that no longer exists — and
    /// `try_claim_for_run_inline` treats `Dependencies` as active, so no later caller can ever
    /// claim it: it waits for a completion that nothing will produce. (PR #61 review, comment 2;
    /// the queued `RunClaim` was given the same repair by PR #6 review, comment 1.)
    #[tokio::test]
    async fn test_inline_runclaim_drop_repairs_from_dependencies() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(32, query.into(), None, envref.clone())
                .to_ref();
        asset.set_status(Status::Recipe).await.unwrap();

        {
            let _claim = asset
                .try_claim_for_run_inline()
                .await
                .unwrap()
                .expect("should claim");
            // The runner parks on a child dependency, then vanishes.
            asset.set_status(Status::Dependencies).await.unwrap();
        }

        // Synchronous repair: the inline guard has no queue to spawn onto, so `Drop` has
        // already run by the time the block ends.
        assert_eq!(
            asset.status().await,
            Status::Recipe,
            "a Dependencies-parked asset whose inline runner was dropped must be re-parked"
        );
        assert!(
            asset
                .try_claim_for_run_inline()
                .await
                .unwrap()
                .is_some(),
            "and it must be claimable again, or nothing can ever run it"
        );
    }

    /// The same for the ordinary case: dropped while `Processing`, with no child involved.
    #[tokio::test]
    async fn test_inline_runclaim_drop_repairs_from_processing() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(33, query.into(), None, envref.clone())
                .to_ref();
        asset.set_status(Status::Recipe).await.unwrap();

        {
            let _claim = asset
                .try_claim_for_run_inline()
                .await
                .unwrap()
                .expect("should claim");
            assert_eq!(asset.status().await, Status::Processing);
        }

        assert_eq!(asset.status().await, Status::Recipe);
    }

    /// `complete()` disarms: a finished run's status is authoritative and must survive the drop.
    #[tokio::test]
    async fn test_inline_runclaim_complete_does_not_repair() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(34, query.into(), None, envref.clone())
                .to_ref();
        asset.set_status(Status::Recipe).await.unwrap();

        let claim = asset
            .try_claim_for_run_inline()
            .await
            .unwrap()
            .expect("should claim");
        claim.complete();
        assert_eq!(asset.status().await, Status::Processing);
    }


    /// An asset that consumed a retained dependency which expired mid-execution must complete
    /// through the production dependency wait path and be labeled `Expired` (staleness
    /// propagation): the produced value is kept but the asset is recomputed on next access.
    #[tokio::test]
    async fn test_wait_for_retained_expired_dependency_labels_asset_expired_on_completion() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");
        let envref = env.to_ref();

        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(32, query.into(), None, envref.clone()).to_ref();
        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            33,
            parse_query("dep").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale dependency"))
            .await
            .unwrap();
        dep.set_status(Status::Expired).await.unwrap();

        let stale_state = envref
            .get_asset_manager()
            .wait_for_dependency(&asset, &dep)
            .await
            .expect("a retained expired dependency should remain usable mid-evaluation");
        assert_eq!(stale_state.try_into_string().unwrap(), "stale dependency");

        asset.run(None).await.unwrap();

        assert_eq!(
            asset.status().await,
            Status::Expired,
            "an asset that used a stale dependency must be labeled Expired"
        );
        // Normal poll_state() now treats Expired as a cache miss (WP-3) — the value is not lost,
        // just no longer served through the normal read path.
        assert!(
            asset.poll_state().await.is_none(),
            "poll_state() must treat Expired as a cache miss"
        );
        // The produced value is still present (used, not discarded) — retrievable via the
        // explicit recovery read.
        let state = asset.poll_state_any_status().await;
        assert!(state.is_some(), "the produced value must be retained");
        assert_eq!(state.unwrap().try_into_string().unwrap(), "Hello, world!");
    }

    /// The wait reports the error; the parent's run decides its status (D1), so the wait itself
    /// leaves the parent unfinished.
    #[tokio::test]
    async fn test_wait_for_evicted_expired_dependency_fails_parent() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let parent = AssetData::<SimpleEnvironment<Value>>::new(
            34,
            parse_query("parent").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let dependency = AssetData::<SimpleEnvironment<Value>>::new(
            35,
            parse_query("dependency").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dependency.set_status(Status::Expired).await.unwrap();

        let error = envref
            .get_asset_manager()
            .wait_for_dependency(&parent, &dependency)
            .await
            .expect_err("an evicted expired dependency has no stale value to use");

        assert!(error
            .to_string()
            .contains("expired and was evicted before its value could be used"));
        assert!(!parent.status().await.is_finished());
    }

    /// `true` when `message` contains "asset " followed by a digit — a runtime id.
    fn names_an_asset_id(message: &str) -> bool {
        message
            .match_indices("asset ")
            .any(|(i, _)| message[i + 6..].starts_with(|c: char| c.is_ascii_digit()))
    }

    /// A keyed dependency that ended `Cancelled` with no stored error is named by its key.
    #[tokio::test]
    async fn dependency_failure_error_names_key() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let parent = AssetData::<SimpleEnvironment<Value>>::new(
            36,
            parse_query("parent").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let key = parse_key("data/b.txt").unwrap();
        let dependency = AssetData::<SimpleEnvironment<Value>>::new(
            37,
            key.clone().into(),
            Some(key),
            envref.clone(),
        )
        .to_ref();
        dependency.set_status(Status::Cancelled).await.unwrap();

        let error = envref
            .get_asset_manager()
            .wait_for_dependency(&parent, &dependency)
            .await
            .expect_err("a cancelled dependency fails the dependent");
        assert!(error.message.contains("data/b.txt"), "{}", error.message);
        assert!(!names_an_asset_id(&error.message), "{}", error.message);
        // Cascade: a cancellation, whose `query` names the cancelled dependency (AC-9, AC-10).
        assert_eq!(error.error_type, ErrorType::Cancelled);
        assert_eq!(error.query.as_deref(), Some("data/b.txt"));
    }

    /// A job that waited in the queue has a `JobSubmitted` message pending when it is claimed,
    /// and the service loop reads it only once the run starts. It must not rewind the running
    /// asset to `Submitted`: `cancel` would take that for an unstarted job, finish it `Cancelled`
    /// at once and discard the result of a command that then completes (AC-1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_job_submitted_does_not_rewind_a_running_asset() {
        use std::sync::atomic::AtomicBool;
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (start, gate) = (started.clone(), release.clone());
        let mut env = SimpleEnvironment::<Value>::new();
        env.command_registry
            .register_async_command(CommandKey::new_name("queued_then_run"), move |_, _, _| {
                let (start, gate) = (start.clone(), gate.clone());
                Box::pin(async move {
                    start.store(true, Ordering::SeqCst);
                    while !gate.load(Ordering::SeqCst) {
                        sleep(Duration::from_millis(2)).await;
                    }
                    Ok(Value::from("completed"))
                })
            })
            .unwrap();
        let envref = env.to_ref();
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            9601,
            parse_query("queued_then_run").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        // Queued without capacity, then claimed: what `JobQueue` does.
        asset.submitted().await.unwrap();
        asset.set_status(Status::Processing).await.unwrap();
        let runner = {
            let asset = asset.clone();
            tokio::spawn(async move { asset.run(None).await })
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            while !started.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the command starts");
        // Give the service loop time to read the stale message.
        sleep(Duration::from_millis(50)).await;
        let running_status = asset.status().await;
        release.store(true, Ordering::SeqCst);
        let _ = tokio::time::timeout(Duration::from_secs(10), runner).await;

        assert_eq!(running_status, Status::Processing, "not rewound to Submitted");
        assert_eq!(asset.status().await, Status::Ready);
    }

    /// The first cause wins, the request wakes a waiter registered before it, and `clear`
    /// forgets it (D4, D6).
    #[tokio::test]
    async fn cancellation_request_first_cause_wins_and_clear_resets() {
        let request = Arc::new(CancellationRequest::new());
        assert!(!request.is_requested());
        assert!(request.cause().is_none());
        let waiter = {
            let request = request.clone();
            tokio::spawn(async move { request.requested().await })
        };
        tokio::task::yield_now().await;
        assert!(request.request(Error::cancelled("first".to_string())));
        assert!(!request.request(Error::cancelled("second".to_string())));
        tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("the waiter is woken")
            .expect("the waiter does not panic");
        assert!(request.is_requested());
        assert_eq!(request.cause().map(|e| e.message.clone()), Some("first".to_string()));
        request.clear();
        assert!(!request.is_requested());
        assert!(request.cause().is_none());
        // Already requested before waiting: completes at once.
        request.request(Error::cancelled("again".to_string()));
        tokio::time::timeout(std::time::Duration::from_secs(5), request.requested())
            .await
            .expect("an earlier request is seen");
    }

    /// An expired-and-evicted keyed dependency is named by its key.
    #[tokio::test]
    async fn evicted_dependency_error_names_key() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let parent = AssetData::<SimpleEnvironment<Value>>::new(
            38,
            parse_query("parent").unwrap().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let key = parse_key("data/evicted.txt").unwrap();
        let dependency = AssetData::<SimpleEnvironment<Value>>::new(
            39,
            key.clone().into(),
            Some(key),
            envref.clone(),
        )
        .to_ref();
        dependency.set_status(Status::Expired).await.unwrap();

        let error = envref
            .get_asset_manager()
            .wait_for_dependency(&parent, &dependency)
            .await
            .expect_err("an evicted expired dependency has no stale value to use");
        assert!(error.message.contains("data/evicted.txt"), "{}", error.message);
        assert!(error
            .message
            .contains("expired and was evicted before its value could be used"));
        assert!(!names_an_asset_id(&error.message), "{}", error.message);
    }

    #[tokio::test]
    async fn test_try_to_start_immediately_false_at_capacity() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(0));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(20, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Submitted).await.unwrap();
        assert!(!queue.try_to_start_immediately(&asset).await.unwrap());
        assert_eq!(queue.running_count(), 0);
    }

    #[tokio::test]
    async fn test_try_to_start_immediately_true_when_already_active() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(21, query.into(), None, envref.clone()).to_ref();
        asset.set_status(Status::Processing).await.unwrap();
        // Already Processing: no claim available -> true, and the reserved slot is released.
        assert!(queue.try_to_start_immediately(&asset).await.unwrap());
        assert_eq!(queue.running_count(), 0);
    }

    #[tokio::test]
    async fn test_local_dependency_fifo_dedup_and_removal() {
        let query = parse_query("test").unwrap();
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(4));
        let mk = |id: u64| {
            AssetData::<SimpleEnvironment<Value>>::new(id, query.clone().into(), None, envref.clone())
                .to_ref()
        };
        let d1 = mk(11);
        let d2 = mk(12);
        let d3 = mk(13);

        queue.push_local_dependency(100, &d1).await;
        queue.push_local_dependency(100, &d2).await;
        queue.push_local_dependency(100, &d1).await; // dedup by id
        queue.push_local_dependency(100, &d3).await;

        assert_eq!(
            queue.pop_local_dependency(100).await.map(|a| a.id()),
            Some(11)
        );
        assert_eq!(
            queue.pop_local_dependency(100).await.map(|a| a.id()),
            Some(12)
        );
        assert_eq!(
            queue.pop_local_dependency(100).await.map(|a| a.id()),
            Some(13)
        );
        assert!(queue.pop_local_dependency(100).await.is_none());

        queue.push_local_dependency(200, &d1).await;
        queue.push_local_dependency(200, &d2).await;
        let taken = queue.take_local_dependencies(200).await;
        assert_eq!(taken.len(), 2);
        assert!(queue.pop_local_dependency(200).await.is_none());
    }

    #[tokio::test]
    async fn test_jobqueue_submit_no_duplicates() {
        let query = parse_query("test").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key.clone(), |_, _, _| {
                // Simulate slow command
                std::thread::sleep(Duration::from_millis(500));
                Ok(Value::from("Hello, world!"))
            })
            .expect("register_command failed");

        let envref = env.to_ref();

        // Create a queue with high capacity so jobs run immediately
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(10));

        // Create one asset
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();

        // Submit the same asset twice
        queue.submit(assetref.clone()).await.unwrap();
        queue.submit(assetref.clone()).await.unwrap();

        // Should only be one job in the queue
        assert_eq!(queue.queued_jobs_count().await, 1);
    }

    #[tokio::test]
    async fn test_jobqueue_submit_respects_capacity() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("slow");
        env.command_registry
            .register_command(key.clone(), |_, _, _| {
                // Simulate slow command
                std::thread::sleep(Duration::from_millis(1000));
                Ok(Value::from("Done"))
            })
            .expect("register_command failed");

        let envref = env.to_ref();

        // Create a queue with capacity 2
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(2));

        // Create and submit 4 assets
        let mut assets = Vec::new();
        for i in 0..4 {
            let query = parse_query("slow").unwrap();
            let asset_data =
                AssetData::<SimpleEnvironment<Value>>::new(i, query.into(), None, envref.clone());
            let assetref = asset_data.to_ref();
            assets.push(assetref.clone());
            queue.submit(assetref).await.unwrap();
        }

        // Give some time for jobs to start
        sleep(Duration::from_millis(50)).await;

        // Should have 2 running and 2 submitted
        let running = queue.running_count();
        assert!(running <= 2, "Running count {} should be <= 2", running);

        // Check that submitted jobs have Submitted status
        let mut submitted_count = 0;
        let mut processing_count = 0;
        for asset in &assets {
            let status = asset.status().await;
            if status == Status::Submitted {
                submitted_count += 1;
            } else if status == Status::Processing {
                processing_count += 1;
            }
        }

        // At least some should be submitted (queued)
        assert!(
            submitted_count >= 2 || processing_count <= 2,
            "With capacity 2, at most 2 should be processing. Got {} processing, {} submitted",
            processing_count,
            submitted_count
        );
    }

    #[tokio::test]
    async fn test_jobqueue_submit_immediate_when_capacity() {
        let query = parse_query("fast").unwrap();
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("fast");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Fast result")))
            .expect("register_command failed");

        let envref = env.to_ref();

        // Create a queue with capacity 5
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(5));

        // Initially running count should be 0
        assert_eq!(queue.running_count(), 0);

        // Submit one asset
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();
        queue.submit(assetref.clone()).await.unwrap();

        // Give some time for the job to start
        sleep(Duration::from_millis(50)).await;

        // Status should be Processing or Ready (if already finished)
        let status = assetref.status().await;
        assert!(
            status == Status::Processing || status == Status::Ready,
            "Expected Processing or Ready, got {:?}",
            status
        );
    }

    #[tokio::test]
    async fn test_jobqueue_cleanup_removes_finished() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("quick");
        env.command_registry
            .register_command(key.clone(), |_, _, _| Ok(Value::from("Quick result")))
            .expect("register_command failed");

        let envref = env.to_ref();

        // Create a queue
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(10));

        // Submit some assets
        for i in 0..3 {
            let query = parse_query("quick").unwrap();
            let asset_data =
                AssetData::<SimpleEnvironment<Value>>::new(i, query.into(), None, envref.clone());
            let assetref = asset_data.to_ref();
            queue.submit(assetref).await.unwrap();
        }

        // Wait for jobs to complete
        sleep(Duration::from_millis(500)).await;

        // Should have 3 jobs in the queue
        let count_before = queue.queued_jobs_count().await;
        assert_eq!(count_before, 3);

        // Cleanup
        let removed = queue.cleanup_completed().await;

        // All 3 should have been removed (they should be Ready by now)
        assert_eq!(
            removed, 3,
            "Expected 3 jobs to be cleaned up, got {}",
            removed
        );
        assert_eq!(queue.queued_jobs_count().await, 0);
    }

    #[tokio::test]
    async fn test_jobqueue_running_count_decrements() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("medium");
        env.command_registry
            .register_command(key.clone(), |_, _, _| {
                // Simulate medium-length command (longer to ensure we catch it running)
                std::thread::sleep(Duration::from_millis(500));
                Ok(Value::from("Medium result"))
            })
            .expect("register_command failed");

        let envref = env.to_ref();

        // Create a queue with capacity 5
        let queue = Arc::new(JobQueue::<SimpleEnvironment<Value>>::new(5));

        // Submit one asset
        let query = parse_query("medium").unwrap();
        let asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(1234, query.into(), None, envref.clone());
        let assetref = asset_data.to_ref();

        // Check running count immediately after submit
        queue.submit(assetref.clone()).await.unwrap();

        // The submit call increments the counter synchronously before spawning
        // So we should see 1 running immediately (or the job may have finished already)
        // Give a tiny bit of time for spawn to start
        sleep(Duration::from_millis(10)).await;

        // Should have 1 running (unless job already finished, which is unlikely with 500ms sleep)
        let running_during = queue.running_count();
        assert!(
            running_during <= 1,
            "Expected at most 1 running job, got {}",
            running_during
        );

        // If the job is still running, verify it
        if running_during == 1 {
            // Wait for job to complete
            sleep(Duration::from_millis(600)).await;

            // Running count should be back to 0
            let running_after = queue.running_count();
            assert_eq!(running_after, 0, "Expected 0 running jobs after completion");
        }

        // Wait for asset to finish (in case timing was off)
        assetref.get().await.ok();

        // Asset should be Ready
        assert_eq!(assetref.status().await, Status::Ready);
    }

    #[tokio::test]
    async fn test_set_without_recipe() {
        // Set binary data on a key without a recipe - should become Source
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("test/set_source").unwrap();
        let binary = b"test data".to_vec();
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = "Text".to_string();
        metadata.type_name = "text".to_string();
        metadata.data_format = Some("txt".to_string());

        let manager = envref.get_asset_manager();
        manager.set_binary(&key, &binary, metadata).await.unwrap();

        // Check the data was stored correctly
        let store = envref.get_async_store();
        assert!(store.contains(&key).await.unwrap());

        let (stored_binary, stored_metadata) = store.get(&key).await.unwrap();
        assert_eq!(stored_binary, binary);
        assert_eq!(stored_metadata.status(), Status::Source);
    }

    #[tokio::test]
    async fn test_set_with_expired_status() {
        // Set with Expired status - should preserve Expired
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("test/set_expired").unwrap();
        let binary = b"expired data".to_vec();
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = "Text".to_string();
        metadata.type_name = "text".to_string();
        metadata.data_format = Some("txt".to_string());
        metadata.status = Status::Expired;

        let manager = envref.get_asset_manager();
        manager.set_binary(&key, &binary, metadata).await.unwrap();

        let store = envref.get_async_store();
        let (_, stored_metadata) = store.get(&key).await.unwrap();
        assert_eq!(stored_metadata.status(), Status::Expired);
    }

    #[tokio::test]
    async fn test_set_with_error_status() {
        // Set with Error status - should preserve Error and not store binary
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("test/set_error").unwrap();
        let binary = b"this should not be stored".to_vec();
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = "Text".to_string();
        metadata.type_name = "text".to_string();
        metadata.data_format = Some("txt".to_string());
        metadata.status = Status::Error;
        metadata.message = "Test error".to_string();

        let manager = envref.get_asset_manager();
        manager.set_binary(&key, &binary, metadata).await.unwrap();

        let store = envref.get_async_store();
        // For error status, empty binary is stored with metadata
        let (stored_binary, stored_metadata) = store.get(&key).await.unwrap();
        assert_eq!(stored_metadata.status(), Status::Error);
        assert!(stored_binary.is_empty());
    }

    #[tokio::test]
    async fn test_set_state_without_recipe() {
        // Set state on a key without a recipe - should become Source
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("test/set_state_source").unwrap();
        let value = Value::from("test state value");
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = value.identifier().to_string();
        metadata.type_name = value.type_name().to_string();
        metadata.data_format = Some("txt".to_string());
        let state = State::from_value_and_metadata(value, Arc::new(metadata.into()));

        let manager = envref.get_asset_manager();
        manager.set_state(&key, state).await.unwrap();

        // Check the asset is in memory with correct status
        let asset = manager.get(&key).await.unwrap();
        assert_eq!(asset.status().await, Status::Source);

        // Should also be in store
        let store = envref.get_async_store();
        assert!(store.contains(&key).await.unwrap());
    }

    #[tokio::test]
    async fn test_untrack_cancels_duplicate_deadlines_for_same_asset() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/untrack_duplicate_deadlines.txt").unwrap();
        let asset = manager.create_asset(key.into());
        asset.set_value(Value::from("keep")).await.unwrap();

        let first = chrono::Utc::now() + chrono::Duration::milliseconds(200);
        let second = first + chrono::Duration::milliseconds(100);

        // This timing test intentionally uses delayed deadlines so both Track messages and the
        // Untrack message are processed before any timer can fire.
        manager.track_expiration(&asset, &ExpirationTime::At(first));
        manager.track_expiration(&asset, &ExpirationTime::At(second));
        manager.untrack_expiration(asset.id());

        sleep(Duration::from_millis(450)).await;
        assert_eq!(asset.status().await, Status::Ready);
    }

    /// WP-3 regression guard: the expiration monitor's heap entry (`TimedAsset`) holds a
    /// `WeakAssetRef`, not a strong `AssetRef`, so a pending timer never keeps a dropped asset's
    /// memory alive. `create_asset` deliberately does not register the asset in the manager's own
    /// map (see its doc comment), so once the local `asset` binding and the tracked-until-later
    /// heap entry are the only possible strong refs, dropping `asset` must let the captured
    /// `WeakAssetRef` fail to upgrade shortly after (a short bounded retry loop, since the
    /// monitor processes the `Track` message asynchronously relative to this test).
    #[tokio::test]
    async fn test_untrack_releases_strong_ref() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/untrack_releases_strong_ref.txt").unwrap();
        let asset = manager.create_asset(key.into());
        asset.set_value(Value::from("keep")).await.unwrap();

        let weak = asset.downgrade();

        // Track with a deadline far in the future: the monitor's heap holds this entry for the
        // rest of the test, so if it held a STRONG ref (pre-WP-3 behavior), the asset would stay
        // alive even after every external strong ref below is dropped.
        let far_future = chrono::Utc::now() + chrono::Duration::hours(1);
        manager.track_expiration(&asset, &ExpirationTime::At(far_future));
        drop(asset);

        for _ in 0..20 {
            if weak.upgrade().is_none() {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("WeakAssetRef::upgrade() should be None: the monitor must hold no strong reference");
    }

    /// WP-3 regression guard: earliest-deadline-wins retracking. Tracking a LATER deadline then
    /// immediately retracking the SAME asset at an EARLIER deadline must fire at the earlier
    /// time, not the later (superseded) one, and must not re-fire once the later deadline also
    /// passes. Timing-control note: uses short real (wall-clock) deadlines rather than
    /// `tokio::time::pause()`/`advance()` because the monitor compares against
    /// `chrono::Utc::now()`, which paused tokio virtual time does not affect — this matches the
    /// convention already used by the other monitor timing tests in this module.
    #[tokio::test]
    async fn test_retrack_earlier_deadline_fires_once() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/retrack_earlier_deadline.txt").unwrap();
        let asset = manager.create_asset(key.into());
        asset.set_value(Value::from("keep")).await.unwrap();

        let later = chrono::Utc::now() + chrono::Duration::milliseconds(600);
        let sooner = chrono::Utc::now() + chrono::Duration::milliseconds(100);
        manager.track_expiration(&asset, &ExpirationTime::At(later));
        manager.track_expiration(&asset, &ExpirationTime::At(sooner));

        // Must not have fired yet (well before the earlier deadline).
        sleep(Duration::from_millis(40)).await;
        assert_eq!(
            asset.status().await,
            Status::Ready,
            "must not fire before the earlier deadline"
        );

        // Must have fired at/near the earlier deadline, not waited for the later one.
        sleep(Duration::from_millis(160)).await;
        assert_eq!(
            asset.status().await,
            Status::Expired,
            "must fire at the earlier deadline, not the later superseded one"
        );

        // Confirm it does not re-fire / change status once the (superseded) later deadline
        // also passes.
        sleep(Duration::from_millis(500)).await;
        assert_eq!(
            asset.status().await,
            Status::Expired,
            "must not re-fire at the superseded later deadline"
        );
    }

    // NOTE: WP-3's planned `test_expire_failure_preserves_processing_asset` (status-aware
    // eviction leaves an in-flight Processing asset in the manager's map after a failed
    // expire()) is already covered by the pre-existing `test_failed_expire_inflight_status_is_
    // not_evicted` test immediately below — no new test added here to avoid duplicating it.

    #[tokio::test]
    async fn test_failed_expire_nonrunning_status_evicts_keyed_asset() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/expire_source_evict.txt").unwrap();
        let asset = manager.create_asset(key.clone().into());
        asset.set_status(Status::Source).await.unwrap();
        let _ = manager
            .assets
            .insert_async(key.clone(), asset.clone())
            .await;

        let deadline = chrono::Utc::now() + chrono::Duration::milliseconds(80);
        // We wait a bounded interval to let the monitor process the scheduled timer deterministically.
        manager.track_expiration(&asset, &ExpirationTime::At(deadline));
        sleep(Duration::from_millis(220)).await;

        assert!(
            !manager.assets.contains_async(&key).await,
            "Source asset should be evicted when expire() fails"
        );
    }

    #[tokio::test]
    async fn test_failed_expire_inflight_status_is_not_evicted() {
        let env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/expire_processing_keep.txt").unwrap();
        let asset = manager.create_asset(key.clone().into());
        asset.set_status(Status::Processing).await.unwrap();
        let _ = manager
            .assets
            .insert_async(key.clone(), asset.clone())
            .await;

        let deadline = chrono::Utc::now() + chrono::Duration::milliseconds(80);
        // This delay gives the monitor enough time to attempt expiration and apply fallback policy.
        manager.track_expiration(&asset, &ExpirationTime::At(deadline));
        sleep(Duration::from_millis(220)).await;

        let entry = manager.assets.get_async(&key).await;
        assert!(entry.is_some(), "Processing asset should remain cached");
        if let Some(entry) = entry {
            assert_eq!(entry.get().id(), asset.id());
        }
    }

    #[tokio::test]
    async fn test_set_state_replacement_untracks_old_timer() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/set_state_untracks_old_timer.txt").unwrap();
        let old_asset = manager.create_asset(key.clone().into());
        old_asset.set_value(Value::from("old")).await.unwrap();
        assert!(manager.try_insert_key_asset(&key, old_asset.clone()).await);

        let old_deadline = chrono::Utc::now() + chrono::Duration::milliseconds(120);
        manager.track_expiration(&old_asset, &ExpirationTime::At(old_deadline));

        let value = Value::from("new");
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = value.identifier().to_string();
        metadata.type_name = value.type_name().to_string();
        metadata.data_format = Some("txt".to_string());
        let state = State::from_value_and_metadata(value, Arc::new(metadata.into()));
        manager.set_state(&key, state).await.unwrap();

        // The wait is required to allow the old deadline to pass and prove stale timer suppression.
        sleep(Duration::from_millis(260)).await;

        assert_eq!(old_asset.status().await, Status::Ready);
        let current = manager.assets.get_async(&key).await.unwrap();
        assert_ne!(current.get().id(), old_asset.id());
    }

    #[tokio::test]
    async fn default_try_insert_key_asset_preserves_original_on_duplicate() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("test/try_insert_default.txt").unwrap();
        let first = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        let second =
            AssetRef::new_from_recipe(manager.next_id_for_asset(), key.clone().into(), Some(key.clone()), envref);

        assert!(manager.try_insert_key_asset(&key, first.clone()).await);
        assert!(!manager.try_insert_key_asset(&key, second).await);
        assert_eq!(
            manager.lookup_key_asset(&key).map(|asset| asset.id()),
            Some(first.id())
        );
    }

    #[tokio::test]
    async fn immediate_try_insert_key_asset_preserves_original_on_duplicate() {
        let envref = ImmediateEnvironment::<Value>::new().to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("test/try_insert_immediate.txt").unwrap();
        let first = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        let second =
            AssetRef::new_from_recipe(manager.next_id_for_asset(), key.clone().into(), Some(key.clone()), envref);

        assert!(manager.try_insert_key_asset(&key, first.clone()).await);
        assert!(!manager.try_insert_key_asset(&key, second).await);
        assert_eq!(
            manager.lookup_key_asset(&key).map(|asset| asset.id()),
            Some(first.id())
        );
    }

    #[tokio::test]
    async fn test_get_key_skips_stale_expired_cached_asset() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let key = parse_key("test/stale_expired_key.txt").unwrap();
        let mut stored = MetadataRecord::new();
        stored.type_identifier = "Text".to_string();
        stored.type_name = "text".to_string();
        stored.data_format = Some("txt".to_string());
        stored.status = Status::Source;
        envref
            .get_async_store()
            .set(&key, b"fresh", &Metadata::MetadataRecord(stored))
            .await
            .unwrap();

        let stale = manager.create_asset(key.clone().into());
        stale.set_status(Status::Expired).await.unwrap();
        let _ = manager
            .assets
            .insert_async(key.clone(), stale.clone())
            .await;

        let fresh = manager.get(&key).await.unwrap();
        assert_ne!(fresh.id(), stale.id());
        assert_ne!(fresh.status().await, Status::Expired);
    }

    #[tokio::test]
    async fn test_get_query_skips_stale_expired_cached_asset() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let command = CommandKey::new_name("stale_query_cmd");
        env.command_registry
            .register_command(command, |_, _, _| Ok(Value::from("ok")))
            .expect("register_command failed");
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let query = parse_query("stale_query_cmd").unwrap();
        let stale = manager.create_asset(query.clone().into());
        stale.set_status(Status::Expired).await.unwrap();
        let _ = manager
            .query_assets
            .insert_async(query.clone(), stale.clone())
            .await;

        let fresh = manager.get_asset(&query).await.unwrap();
        assert_ne!(fresh.id(), stale.id());
        assert_ne!(fresh.status().await, Status::Expired);
    }

    // ==================================================================================
    // Progress after completion — `design/finished-asset-progress-contract/`
    // ==================================================================================

    #[test]
    fn finished_progress_follows_the_contract() {
        assert_eq!(super::finished_progress(&ProgressEntry::off()), None);
        let done = ProgressEntry::done("Loaded 3 rows".to_string());
        assert_eq!(super::finished_progress(&done), Some(done.clone()));
        for unfinished in [
            ProgressEntry::tick("Working".to_string()),
            ProgressEntry::new("Loading".to_string(), 3, 10),
        ] {
            let finished = super::finished_progress(&unfinished).expect("started progress");
            assert!(finished.is_done(), "{finished:?}");
            assert_eq!(finished.message, unfinished.message);
        }
    }

    /// Registers `report_done`, `report_partial`, `silent` and `tick_then_fail`.
    fn register_progress_commands<E: Environment<Value = Value>>(
        registry: &mut crate::commands::CommandRegistry<E>,
    ) {
        registry
            .register_command(CommandKey::new_name("report_done"), |_, _, context| {
                context.progress(ProgressEntry::done("Loaded 3 rows".to_string()))?;
                Ok(Value::from("done"))
            })
            .expect("register report_done");
        registry
            .register_command(CommandKey::new_name("report_partial"), |_, _, context| {
                context.progress(ProgressEntry::new("Loading".to_string(), 3, 10))?;
                Ok(Value::from("partial"))
            })
            .expect("register report_partial");
        registry
            .register_command(CommandKey::new_name("silent"), |_, _, _| {
                Ok(Value::from("silent"))
            })
            .expect("register silent");
        registry
            .register_command(CommandKey::new_name("tick_then_fail"), |_, _, context| {
                context.progress(ProgressEntry::tick("Working".to_string()))?;
                Err(Error::general_error("deliberate failure".to_string()))
            })
            .expect("register tick_then_fail");
    }

    /// Run `query` under the spawning (`inline == false`) or the inline harness and return the
    /// finished asset's primary progress. The asset is built directly, so a failing evaluation
    /// still leaves an asset to inspect.
    async fn finished_primary_progress<E: Environment<Value = Value>>(
        envref: &EnvRef<E>,
        query: &str,
        inline: bool,
    ) -> ProgressEntry {
        let asset = AssetData::<E>::new(
            envref.get_asset_manager().next_id_for_asset(),
            parse_query(query).expect("query").into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let _ = if inline {
            asset.run_inline(None).await
        } else {
            asset.run(None).await
        };
        assert!(asset.status().await.is_finished(), "{query}");
        asset.get_metadata().await.expect("metadata").primary_progress()
    }

    fn progress_env_native() -> EnvRef<SimpleEnvironment<Value>> {
        let mut env = SimpleEnvironment::<Value>::new();
        register_progress_commands(&mut env.command_registry);
        env.to_ref()
    }

    fn progress_env_inline() -> EnvRef<ImmediateEnvironment<Value>> {
        let mut env = ImmediateEnvironment::<Value>::new();
        register_progress_commands(&mut env.command_registry);
        env.to_ref()
    }

    async fn scenario_finished_progress<E: Environment<Value = Value>>(
        envref: EnvRef<E>,
        inline: bool,
    ) {
        let done = finished_primary_progress(&envref, "report_done", inline).await;
        assert!(done.is_done(), "{done:?}");
        assert_eq!(done.message, "Loaded 3 rows", "the command's own final message is kept");

        let partial = finished_primary_progress(&envref, "report_partial", inline).await;
        assert!(partial.is_done(), "{partial:?}");
        assert_eq!(partial.message, "Loading");

        let silent = finished_primary_progress(&envref, "silent", inline).await;
        assert!(silent.is_off(), "no progress started, so no bar: {silent:?}");

        let failed = finished_primary_progress(&envref, "tick_then_fail", inline).await;
        assert!(failed.is_done(), "a finished asset never shows an unfinished bar: {failed:?}");
        assert_eq!(failed.message, "Working");
    }

    /// A keyed asset saved in the background keeps the finalized progress in the store: the value
    /// write must not land the metadata it captured before `finalize_primary_progress` on top of
    /// the newer snapshot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_value_write_keeps_finalized_progress() {
        let mut env = SimpleEnvironment::<Value>::new();
        register_progress_commands(&mut env.command_registry);
        env.with_async_store(Box::new(crate::store::AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let mut keys = Vec::new();
        for i in 0..40 {
            let key = parse_key(&format!("partial{i}.txt")).expect("key");
            let asset = AssetData::<SimpleEnvironment<Value>>::new(
                envref.get_asset_manager().next_id_for_asset(),
                parse_query("report_partial").expect("query").into(),
                Some(key.clone()),
                envref.clone(),
            )
            .to_ref();
            asset.run(None).await.expect("run");
            assert!(asset.get_metadata().await.expect("metadata").primary_progress().is_done());
            keys.push(key);
        }
        // Longer than the saver's debounce interval, so every queued write has landed.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        for key in keys {
            let (_bytes, stored) = envref.get_async_store().get(&key).await.expect("stored");
            let progress = stored.primary_progress();
            assert!(progress.is_done(), "{key}: {progress:?}");
        }
    }

    #[tokio::test]
    async fn finished_run_progress_contract_native() {
        scenario_finished_progress(progress_env_native(), false).await;
    }

    #[tokio::test]
    async fn finished_run_progress_contract_inline() {
        scenario_finished_progress(progress_env_inline(), true).await;
    }

    /// The same evaluation, repeated on fresh environments, always leaves the same progress.
    #[tokio::test]
    async fn finished_progress_is_deterministic_native() {
        for _ in 0..100 {
            let progress =
                finished_primary_progress(&progress_env_native(), "report_done", false).await;
            assert!(progress.is_done(), "{progress:?}");
            assert_eq!(progress.message, "Loaded 3 rows");
        }
    }

    #[tokio::test]
    async fn finished_progress_is_deterministic_inline() {
        for _ in 0..100 {
            let progress =
                finished_primary_progress(&progress_env_inline(), "report_done", true).await;
            assert!(progress.is_done(), "{progress:?}");
            assert_eq!(progress.message, "Loaded 3 rows");
        }
    }

    // ==================================================================================
    // Recovery reads defer a placeholder to the store — `design/recovery-read-defers-placeholder/`
    // ==================================================================================

    /// A memory store holding `data/a.txt` as a `Ready` text value when `stored`.
    async fn placeholder_store(stored: bool) -> Result<AsyncMemoryStore, Box<dyn std::error::Error>> {
        let store = AsyncMemoryStore::new(&Key::new());
        if stored {
            let mut record = MetadataRecord::new();
            record.with_type_identifier("Text".to_owned());
            record.with_type_name("text".to_owned());
            record.data_format = Some("txt".to_owned());
            record.with_status(Status::Ready);
            store
                .set(&parse_key("data/a.txt")?, b"hello", &Metadata::MetadataRecord(record))
                .await?;
        }
        Ok(store)
    }

    /// An unrun placeholder for `key` — what a concurrent `get` maps before it fast-tracks.
    fn placeholder<E: Environment>(envref: &EnvRef<E>, key: &Key) -> AssetRef<E> {
        AssetRef::new_from_recipe(
            envref.get_asset_manager().next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        )
    }

    /// Both recovery reads, with the placeholder mapped: the stored value when `stored`, else
    /// `None`.
    async fn assert_recovery_reads<E: Environment<Value = Value>>(
        envref: &EnvRef<E>,
        key: &Key,
        stored: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let manager = envref.get_asset_manager();
        let live = manager.lookup_key_asset(key).expect("the placeholder is mapped");
        assert!(super::live_status_defers_to_store(live.status().await));
        let binary = manager.get_binary_any_status(key).await?;
        let state = manager.get_any_status(key).await?;
        if stored {
            let (bytes, metadata) = binary.expect("the stored bytes, not None");
            assert_eq!(bytes.as_slice(), b"hello");
            assert_eq!(metadata.status(), Status::Ready);
            assert_eq!(state.expect("the stored value").try_into_string()?, "hello");
        } else {
            assert!(binary.is_none());
            assert!(state.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn recovery_reads_defer_placeholder_to_store_default() -> Result<(), Box<dyn std::error::Error>>
    {
        for stored in [true, false] {
            let mut env = SimpleEnvironment::<Value>::new();
            env.with_async_store(Box::new(placeholder_store(stored).await?));
            let envref = env.to_ref();
            let key = parse_key("data/a.txt")?;
            let asset = placeholder(&envref, &key);
            assert!(envref.get_asset_manager().try_insert_key_asset(&key, asset).await);
            assert_recovery_reads(&envref, &key, stored).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn recovery_reads_defer_placeholder_to_store_immediate(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for stored in [true, false] {
            let mut env = ImmediateEnvironment::<Value>::new();
            env.with_async_store(Box::new(placeholder_store(stored).await?));
            let envref = env.to_ref();
            let key = parse_key("data/a.txt")?;
            let asset = placeholder(&envref, &key);
            assert!(envref.get_asset_manager().try_insert_key_asset(&key, asset).await);
            assert_recovery_reads(&envref, &key, stored).await?;
        }
        Ok(())
    }

    // ==================================================================================
    // An edge recorded against a superseded version — `design/dependency-edge-superseded-version/`
    // ==================================================================================

    /// A keyed dependent `idx.txt` in `Processing`, and a `Ready` keyed dependency `a.txt` whose
    /// value carries `observed`; the map holds `current` for `a.txt` when given. Returns whether
    /// recording the edge put the dependent on the stale-dependency route.
    async fn edge_marks_stale(observed: Option<Version>, current: Option<Version>) -> bool {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let a = parse_key("a.txt").unwrap();
        let idx = parse_key("idx.txt").unwrap();
        let dependent = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            idx.clone().into(),
            Some(idx),
            envref.clone(),
        );
        dependent.set_status(Status::Processing).await.unwrap();
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(
            manager.next_id_for_asset(),
            a.clone().into(),
            Some(a.clone()),
            envref.clone(),
        );
        d.status = Status::Ready;
        d.data = Some(Arc::new(Value::from("a")));
        let _ = d.metadata.set_version(observed);
        let dependency = d.to_ref();
        if let Some(current) = current {
            let _ = manager
                .dependency_manager()
                .register_version(&DependencyKey::from(&a), current)
                .await;
        }
        dependent
            .record_dependency_on_asset(&dependency)
            .await
            .unwrap();
        let stale = dependent.data.read().await.stale_dependency.clone();
        if let Some(key) = &stale {
            assert_eq!(key, &DependencyKey::from(&a));
        }
        stale.is_some()
    }

    /// `runtime-dependency-record-superseded-check` AC-2: a dependency rewritten after the
    /// completion check but before the edge existed is caught once the edges are registered.
    #[tokio::test]
    async fn superseded_after_tracking_expires_the_asset() {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();
        let a = DependencyKey::from(&parse_key("a.txt").unwrap());
        let idx = parse_key("idx.txt").unwrap();
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(
            manager.next_id_for_asset(),
            idx.clone().into(),
            Some(idx),
            envref.clone(),
        );
        d.status = Status::Ready;
        d.data = Some(Arc::new(Value::from("idx")));
        let _ = d.metadata.set_version(Some(Version::new(5)));
        let _ = d
            .metadata
            .add_dependency(DependencyRecord::new(a.clone(), Version::new(1)));
        let asset = d.to_ref();
        dm.register_version(&a, Version::new(1)).await;
        let _ = dm.track_asset(&asset).await;
        // Written in the window: the map moves on, nothing cascades.
        dm.register_version_sync(&a, Version::new(2));
        assert_eq!(
            asset.status().await,
            Status::Ready,
            "the premise: not yet expired"
        );

        asset.expire_if_superseded().await.unwrap();
        assert_eq!(asset.status().await, Status::Expired);
        let reason = asset.get_metadata().await.unwrap().expiry_reason();
        assert_eq!(
            reason,
            Some(ExpiryReason::Direct {
                cause: ExpiryCause::StaleDependency { dependency: a }
            })
        );
    }

    /// A replaced asset is not expired by the post-tracking check: expiring would persist its
    /// metadata under the key, over the replacement's.
    #[tokio::test]
    async fn superseded_after_tracking_leaves_a_replaced_asset_alone() {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();
        let a = DependencyKey::from(&parse_key("a.txt").unwrap());
        let idx = parse_key("idx.txt").unwrap();
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(
            manager.next_id_for_asset(),
            idx.clone().into(),
            Some(idx.clone()),
            envref.clone(),
        );
        d.status = Status::Ready;
        d.data = Some(Arc::new(Value::from("idx")));
        let _ = d.metadata.set_version(Some(Version::new(5)));
        let _ = d
            .metadata
            .add_dependency(DependencyRecord::new(a.clone(), Version::new(1)));
        let asset = d.to_ref();
        dm.register_version(&a, Version::new(1)).await;
        let _ = dm.track_asset(&asset).await;
        dm.register_version_sync(&a, Version::new(2));

        let mut r = AssetData::<SimpleEnvironment<Value>>::new(
            manager.next_id_for_asset(),
            idx.clone().into(),
            Some(idx.clone()),
            envref.clone(),
        );
        r.status = Status::Override;
        r.data = Some(Arc::new(Value::from("replacement")));
        assert!(manager.try_insert_key_asset(&idx, r.to_ref()).await);

        asset.expire_if_superseded().await.unwrap();
        assert_eq!(asset.status().await, Status::Ready);
    }

    /// The map already holds a different concrete version: the dependent is stale at birth.
    #[tokio::test]
    async fn edge_against_superseded_version_marks_dependent_stale() {
        assert!(edge_marks_stale(Some(Version::new(1)), Some(Version::new(2))).await);
    }

    #[tokio::test]
    async fn edge_with_unknown_version_marks_nothing() {
        assert!(!edge_marks_stale(Some(Version::unknown()), Some(Version::new(2))).await);
        assert!(!edge_marks_stale(Some(Version::new(1)), Some(Version::unknown())).await);
        assert!(!edge_marks_stale(Some(Version::new(1)), None).await);
    }

    #[tokio::test]
    async fn edge_with_current_version_marks_nothing() {
        assert!(!edge_marks_stale(Some(Version::new(2)), Some(Version::new(2))).await);
    }

    /// Iterates the module's `ALL_STATUSES`; a new variant must be added there. The exhaustive
    /// match in `written_status` already makes the compiler flag that function.
    #[test]
    fn written_status_keeps_expired_and_error() {
        for status in ALL_STATUSES {
            let expected = match status {
                Status::Expired | Status::Error => Some(status),
                Status::None
                | Status::Directory
                | Status::Recipe
                | Status::Submitted
                | Status::Dependencies
                | Status::Processing
                | Status::Partial
                | Status::Storing
                | Status::Ready
                | Status::Cancelled
                | Status::Source
                | Status::Override
                | Status::Volatile => None,
            };
            assert_eq!(super::written_status(status), expected, "{status:?}");
        }
    }

    #[test]
    fn written_status_defers_others_to_recipe() {
        assert_eq!(super::written_status_with_recipe(true), Status::Override);
        assert_eq!(super::written_status_with_recipe(false), Status::Source);
    }

    /// `remove_query_asset_if` decides by id: a stale id leaves the replacement in place, the
    /// current id removes it. Atomicity is structural (one `remove_if_async` call), as for
    /// `remove_key_asset_if_respects_id`.
    #[tokio::test]
    async fn remove_query_asset_if_respects_id() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let manager = envref.get_asset_manager();
        let query = parse_query("conditional_query_cmd").unwrap();
        let stale = manager.create_asset(query.clone().into());
        let replacement = manager.create_asset(query.clone().into());
        let _ = manager
            .query_assets
            .insert_async(query.clone(), replacement.clone())
            .await;

        assert!(!manager.remove_query_asset_if(&query, stale.id()).await);
        assert_eq!(
            manager.lookup_query_asset(&query).map(|a| a.id()),
            Some(replacement.id()),
            "the replacement survives the stale asset's cleanup"
        );
        assert!(manager.remove_query_asset_if(&query, replacement.id()).await);
        assert!(manager.lookup_query_asset(&query).is_none());
    }

    /// `remove_expired_from_maps`: query first, key as fallback, a replacement in either slot
    /// survives, and an ad-hoc asset (neither) removes nothing.
    #[tokio::test]
    async fn remove_expired_from_maps_respects_replacements() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let manager = envref.get_asset_manager();
        let query = parse_query("conditional_maps_cmd").unwrap();
        let key = parse_key("conditional/maps.txt").unwrap();

        let stale = manager.create_asset(query.clone().into());
        let replacement = manager.create_asset(query.clone().into());
        let _ = manager
            .query_assets
            .insert_async(query.clone(), replacement.clone())
            .await;
        assert!(manager.try_insert_key_asset(&key, replacement.clone()).await);

        // Stale id: neither slot is touched.
        assert!(
            !manager
                .remove_expired_from_maps(stale.id(), Some(&query), Some(&key))
                .await
        );
        assert!(manager.lookup_query_asset(&query).is_some());
        assert!(manager.lookup_key_asset(&key).is_some());

        // Matching id: the query slot is removed first and the key slot is left alone.
        assert!(
            manager
                .remove_expired_from_maps(replacement.id(), Some(&query), Some(&key))
                .await
        );
        assert!(manager.lookup_query_asset(&query).is_none());
        assert!(manager.lookup_key_asset(&key).is_some());

        // No query entry any more: the key slot is the fallback.
        assert!(
            manager
                .remove_expired_from_maps(replacement.id(), Some(&query), Some(&key))
                .await
        );
        assert!(manager.lookup_key_asset(&key).is_none());

        // Ad-hoc: nothing to remove.
        assert!(
            !manager
                .remove_expired_from_maps(replacement.id(), None, None)
                .await
        );
    }

    /// A dependency resolved at scheduling time that is a stale terminal Error is evicted and
    /// rebuilt — the same cache-miss policy as top-level `get`/`get_asset`, not left cached to
    /// fail every dependent. (Regression: `get_dependency_asset` previously evicted only Expired.)
    #[tokio::test]
    async fn test_get_dependency_skips_stale_error_cached_asset() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let command = CommandKey::new_name("dep_error_cmd");
        env.command_registry
            .register_command(command, |_, _, _| Ok(Value::from("ok")))
            .expect("register_command failed");
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let query = parse_query("dep_error_cmd").unwrap();
        let stale = manager.create_asset(query.clone().into());
        stale.set_status(Status::Error).await.unwrap();
        let _ = manager
            .query_assets
            .insert_async(query.clone(), stale.clone())
            .await;

        let parent = manager.create_asset(parse_query("dep_error_parent").unwrap().into());
        let fresh = manager.get_dependency_asset(&parent, &query).await.unwrap();
        assert_ne!(
            fresh.id(),
            stale.id(),
            "stale Error dependency must be evicted"
        );
        assert_ne!(fresh.status().await, Status::Error);
    }

    /// Same policy for a stale Cancelled dependency.
    #[tokio::test]
    async fn test_get_dependency_skips_stale_cancelled_cached_asset() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let command = CommandKey::new_name("dep_cancelled_cmd");
        env.command_registry
            .register_command(command, |_, _, _| Ok(Value::from("ok")))
            .expect("register_command failed");
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();

        let query = parse_query("dep_cancelled_cmd").unwrap();
        let stale = manager.create_asset(query.clone().into());
        stale.set_status(Status::Cancelled).await.unwrap();
        let _ = manager
            .query_assets
            .insert_async(query.clone(), stale.clone())
            .await;

        let parent = manager.create_asset(parse_query("dep_cancelled_parent").unwrap().into());
        let fresh = manager.get_dependency_asset(&parent, &query).await.unwrap();
        assert_ne!(
            fresh.id(),
            stale.id(),
            "stale Cancelled dependency must be evicted"
        );
        assert_ne!(fresh.status().await, Status::Cancelled);
    }

    #[tokio::test]
    async fn test_remove_asset() {
        // First set an asset, then remove it
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("test/to_remove").unwrap();
        let binary = b"to be removed".to_vec();
        let mut metadata = MetadataRecord::new();
        metadata.type_identifier = "Text".to_string();
        metadata.type_name = "text".to_string();
        metadata.data_format = Some("txt".to_string());

        let manager = envref.get_asset_manager();
        manager.set_binary(&key, &binary, metadata).await.unwrap();

        // Verify it exists
        let store = envref.get_async_store();
        assert!(store.contains(&key).await.unwrap());

        // Remove it
        manager.remove(&key).await.unwrap();

        // Verify it's gone from store
        assert!(!store.contains(&key).await.unwrap());
    }

    #[tokio::test]
    async fn test_override_status() {
        // Test that Override status has correct properties
        assert!(Status::Override.has_data());
        assert!(Status::Override.is_finished());
        assert!(!Status::Override.is_processing());
        assert!(!Status::Override.can_have_tracked_dependencies());
    }

    #[tokio::test]
    async fn test_evaluate_store_failure_keeps_value_and_sets_warning() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(FailingSetStore));
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key, |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let query = parse_query("test/out.txt").unwrap();
        let mut recipe: Recipe = query.into();
        recipe.cwd = Some("a/b".to_string());
        let store_key = recipe.store_to_key().unwrap().unwrap();

        // Keyed, as the production construction for such a recipe would be.
        let mut asset_data = AssetData::<SimpleEnvironment<Value>>::new(
            9001,
            recipe,
            Some(store_key),
            envref.clone(),
        );
        asset_data.save_in_background = false;
        let assetref = asset_data.to_ref();

        assetref.run(None).await.unwrap();
        let state = assetref.get().await.unwrap();
        assert_eq!(state.try_into_string().unwrap(), "Hello, world!");
        assert_eq!(
            assetref.persistence_status().await,
            PersistenceStatus::NotPersisted
        );

        let metadata = assetref.get_metadata().await.unwrap();
        if let Metadata::MetadataRecord(meta) = metadata {
            dbg!(meta.log.clone());
            let warning = meta.log.iter().find(|entry| {
                entry.message.contains("Persistence status NotPersisted")
                    && entry.message.contains("intentional store set failure")
            });
            assert!(
                warning.is_some(),
                "Expected persistence warning with complete error details"
            );
        } else {
            panic!("Expected MetadataRecord");
        }
    }

    /// A non-keyed asset does not attempt to persist, so it records no persistence failure.
    ///
    /// This replaces `test_evaluate_missing_store_key_sets_warning_and_returns_value`, which
    /// asserted the opposite: that such an asset tried to write, failed with "Cannot determine
    /// key to store asset", and warned. Only a keyed asset has a place in the store, so there is
    /// nothing to attempt and nothing to warn about — a warning on every query evaluation was
    /// noise reporting a non-problem.
    #[tokio::test]
    async fn evaluate_non_keyed_asset_does_not_attempt_persistence() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let key = CommandKey::new_name("test");
        env.command_registry
            .register_command(key, |_, _, _| Ok(Value::from("Hello, world!")))
            .expect("register_command failed");

        let envref = env.to_ref();
        let query = parse_query("test").unwrap();
        let mut asset_data =
            AssetData::<SimpleEnvironment<Value>>::new(9002, query.into(), None, envref.clone());
        asset_data.save_in_background = false;
        let assetref = asset_data.to_ref();

        assetref.run(None).await.unwrap();
        let state = assetref.get().await.unwrap();
        assert_eq!(state.try_into_string().unwrap(), "Hello, world!");
        assert_eq!(assetref.key().await, None, "a query asset is not keyed");

        let metadata = assetref.get_metadata().await.unwrap();
        if let Metadata::MetadataRecord(meta) = metadata {
            let attempted = meta
                .log
                .iter()
                .find(|entry| entry.message.contains("Cannot determine key to store asset"));
            assert!(
                attempted.is_none(),
                "a non-keyed asset must not attempt a store write, so it must not warn \
                 about failing one; got: {:?}",
                attempted
            );
        } else {
            panic!("Expected MetadataRecord");
        }
    }

    #[tokio::test]
    async fn test_set_value_persists_when_possible_and_marks_persisted() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let query = parse_query("dummy/value.txt").unwrap();
        let mut recipe: Recipe = query.into();
        recipe.cwd = Some("persist".to_owned());
        let store_key = recipe.store_to_key().unwrap().unwrap();

        let mut asset_data = AssetData::<SimpleEnvironment<Value>>::new(
            9003,
            recipe,
            Some(store_key.clone()),
            envref.clone(),
        );
        asset_data.save_in_background = false;
        let assetref = asset_data.to_ref();

        assetref.set_value(Value::from("Persist me")).await.unwrap();

        assert_eq!(
            assetref.persistence_status().await,
            PersistenceStatus::Persisted
        );
        let store = envref.get_async_store();
        assert!(store.contains(&store_key).await.unwrap());
        let (data, _) = store.get(&store_key).await.unwrap();
        assert_eq!(data, b"Persist me");
    }

    // ==================================================================================
    // expired-binary-read-safety: the read contract for binary data.
    // Examples 1-3 and U4-U11, I1 from specs/design/expired-binary-read-safety/.
    // ==================================================================================

    /// All fifteen statuses, for the tests that sweep them.
    const ALL_STATUSES: [Status; 15] = [
        Status::None,
        Status::Directory,
        Status::Recipe,
        Status::Submitted,
        Status::Dependencies,
        Status::Processing,
        Status::Partial,
        Status::Error,
        Status::Storing,
        Status::Expired,
        Status::Cancelled,
        Status::Ready,
        Status::Source,
        Status::Override,
        Status::Volatile,
    ];

    /// An AssetData parked in `status`, holding cached bytes (and optionally a value).
    ///
    /// Assigning the fields directly keeps these tests about the gate rather than about how each
    /// status is reached; the in-file test module can do this, integration tests cannot.
    fn asset_with_binary(
        id: u64,
        status: Status,
        with_value: bool,
        envref: EnvRef<SimpleEnvironment<Value>>,
    ) -> AssetData<SimpleEnvironment<Value>> {
        let key = parse_key("gate/subject.txt").expect("test key");
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(id, key.clone().into(), Some(key.clone()), envref.clone());
        d.binary = Some(Arc::new(b"bytes that must not escape".to_vec()));
        if with_value {
            d.data = Some(Arc::new(Value::from("v")));
        }
        d.status = status;
        d
    }

    fn test_envref() -> EnvRef<SimpleEnvironment<Value>> {
        SimpleEnvironment::<Value>::new().to_ref()
    }

    // ==================================================================================
    // Stale-dependency status finalization — `stale-dependency-status-finalization` U1-U8.
    //
    // These build the asset the way `evaluate` does — value installed under the write lock —
    // and deliberately NOT through `set_value`, which sets `Ready`, notifies, *and persists*.
    // A U3 written on `set_value` would assert "before persistence" after persisting.
    // ==================================================================================

    /// Installs a value the way `evaluate` does, leaving the status untouched.
    async fn stale_dep_fixture(
        id: u64,
        stale: bool,
        volatile: bool,
    ) -> AssetRef<SimpleEnvironment<Value>> {
        let envref = test_envref();
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            id,
            parse_query("test").expect("query").into(),
            None,
            envref.clone(),
        )
        .to_ref();
        // The asset holds its environment weakly and the callers keep only the asset, so the
        // fixture's environment is deliberately kept for the rest of the test process.
        std::mem::forget(envref);
        {
            let mut lock = asset.data.write().await;
            lock.data = Some(Arc::new(Value::from("value")));
            // The dependency a real run would have noted through `note_expired_dependency`.
            lock.stale_dependency = stale.then(|| DependencyKey::new("-R/stale/input.csv"));
            lock.is_volatile = volatile;
        }
        asset
    }

    /// **I4 — the dependency-manager decision.**
    ///
    /// `track_asset` refuses an `Expired` asset. Letting that refusal stand would leave the graph
    /// asserting the key still holds its previous content, and every dependent recorded against
    /// the old version uninvalidated. A stale-dependency asset holds *new* content with a new
    /// version and is `Expired` only in the "do not cache me" sense, so its version is registered
    /// directly.
    ///
    /// Asserted through the dependency manager rather than through a dependent asset: the
    /// registration is the decision, and `register_version` invalidating dependents on a change is
    /// existing, separately tested behaviour.
    #[tokio::test]
    async fn stale_dependency_registers_its_version() -> Result<(), Box<dyn std::error::Error>> {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let cmd = CommandKey::new_name("i4_value");
        env.command_registry
            .register_command(cmd, |_, _, _| Ok(Value::from("i4 content")))?;

        // A real recipe, resolved through a provider: `bound_owner_key` needs the asset's *query*
        // to be key-shaped and the *recipe* to target that same key, which is what a recipes.yaml
        // entry produces. A bare command query answers `None` and the branch correctly does
        // nothing — see `delegating_stale_dependency_registers_nothing`.
        let key = parse_key("i4.txt")?;
        let mut rl = crate::recipes::RecipeList::new();
        rl.add_recipe(crate::recipes::Recipe::new(
            "i4_value/i4.txt".to_string(),
            "i4".into(),
            "keyed, owned".into(),
        )?);
        let store = crate::store::AsyncMemoryStore::new(&Key::new());
        store
            .set(
                &parse_key("recipes.yaml")?,
                serde_yaml::to_string(&rl)?.as_bytes(),
                &Metadata::new(),
            )
            .await?;
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        let envref = env.to_ref();
        let dep_key = crate::metadata::DependencyKey::from(&key);
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();

        // The graph already believes this key holds some earlier content.
        let old = Version::new(4242);
        let _ = dm.register_version(&dep_key, old).await;
        assert_eq!(dm.get_version(&dep_key).await, Some(old));

        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            9703,
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        )
        .to_ref();
        // Only the key's *registered owner* registers a version — `bound_owner_key` returns
        // `None` otherwise. Without this the branch correctly does nothing, which is what
        // `delegating_stale_dependency_registers_nothing` asserts.
        assert!(
            manager.try_insert_key_asset(&key, asset.clone()).await,
            "the asset must be the registered owner of its key for this path"
        );

        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            9704,
            parse_query("dep")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale input")).await?;
        dep.set_status(Status::Expired).await?;
        let _ = manager.wait_for_dependency(&asset, &dep).await?;

        asset.run(None).await?;
        assert_eq!(asset.status().await, Status::Expired);

        let registered = dm.get_version(&dep_key).await;
        assert!(
            registered.is_some() && registered != Some(old),
            "the new content's version must be registered even though the asset is Expired; \
             leaving the old one would tell the graph the key still holds what it held before"
        );
        Ok(())
    }

    /// **I8 — a keyed non-owner registers nothing**, which is what keeps a *delegating* asset from
    /// writing under the real owner's key. Delegation waits through `wait_for_dependency`, the same
    /// call that sets the stale flag, so a delegating asset can reach this branch carrying it.
    ///
    /// The guard is `bound_owner_key()` rather than `lock.key`: the former is ownership-aware and
    /// returns `None` here, the latter would have returned the key and overwritten the owner's
    /// version.
    #[tokio::test]
    async fn delegating_stale_dependency_registers_nothing() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let cmd = CommandKey::new_name("i8_value");
        env.command_registry
            .register_command(cmd, |_, _, _| Ok(Value::from("i8 content")))?;
        env.with_async_store(Box::new(crate::store::AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("i8.txt")?;
        let dep_key = crate::metadata::DependencyKey::from(&key);
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();

        let owners_version = Version::new(8888);
        let _ = dm.register_version(&dep_key, owners_version).await;

        // Keyed, with a recipe that does target the key — so the only thing making
        // `bound_owner_key` answer `None` is that this asset is not the registered owner. That
        // is the shape of a delegating asset, and it is what must register nothing.
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            9709,
            parse_query("i8_value/i8.txt")?.into(),
            Some(key.clone()),
            envref.clone(),
        )
        .to_ref();
        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            9710,
            parse_query("dep")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale input")).await?;
        dep.set_status(Status::Expired).await?;
        let _ = manager.wait_for_dependency(&asset, &dep).await?;

        asset.run(None).await?;
        assert_eq!(asset.status().await, Status::Expired);
        assert_eq!(
            dm.get_version(&dep_key).await,
            Some(owners_version),
            "a non-owner must not overwrite the registered owner's version"
        );
        Ok(())
    }

    /// I7 — volatility wins, and a volatile keyed asset keeps being written.
    #[tokio::test]
    async fn volatile_keyed_stale_dependency_stays_volatile() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let cmd = CommandKey::new_name("i7_value");
        env.command_registry
            .register_command(cmd, |_, _, _| Ok(Value::from("volatile content")))?;
        env.with_async_store(Box::new(crate::store::AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let key = parse_key("i7.txt")?;
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            9705,
            parse_query("i7_value")?.into(),
            Some(key.clone()),
            envref.clone(),
        )
        .to_ref();
        {
            let mut lock = asset.data.write().await;
            lock.is_volatile = true;
        }

        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            9706,
            parse_query("dep")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale input")).await?;
        dep.set_status(Status::Expired).await?;
        let _ = envref
            .get_asset_manager()
            .wait_for_dependency(&asset, &dep)
            .await?;

        asset.run(None).await?;
        assert_eq!(
            asset.status().await,
            Status::Volatile,
            "a volatile result is never reused, so Expired would add nothing and would erase \
             the fact that it was volatile"
        );
        Ok(())
    }

    /// I3 — a non-keyed asset must not attempt a write at all. Attempting and failing deep inside
    /// `save_to_store` would record a spurious "cannot determine key" warning on every query.
    #[tokio::test]
    async fn non_keyed_stale_dependency_writes_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let cmd = CommandKey::new_name("i3_value");
        env.command_registry
            .register_command(cmd, |_, _, _| Ok(Value::from("i3 content")))?;
        env.with_async_store(Box::new(crate::store::AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();

        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            9707,
            parse_query("i3_value")?.into(),
            None, // not keyed
            envref.clone(),
        )
        .to_ref();
        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            9708,
            parse_query("dep")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale input")).await?;
        dep.set_status(Status::Expired).await?;
        let _ = envref
            .get_asset_manager()
            .wait_for_dependency(&asset, &dep)
            .await?;

        asset.run(None).await?;
        assert_eq!(asset.status().await, Status::Expired);

        let metadata = asset.get_metadata().await?;
        if let Metadata::MetadataRecord(ref mr) = metadata {
            assert!(
                !mr.log
                    .iter()
                    .any(|e| e.message.contains("Cannot determine key")),
                "a non-keyed asset must not attempt a write, so no key warning may appear"
            );
        }
        Ok(())
    }

    /// **I2 — the test the whole design exists for.**
    ///
    /// A *keyed* asset that consumed a stale dependency must be written to the store as `Expired`.
    /// Before the fix it was written `Ready` and only then relabelled in memory, with nothing
    /// writing again, so a later process reading that entry served a result the producing run had
    /// already concluded was stale.
    ///
    /// **Why this is a unit test rather than an end-to-end one.** Reaching
    /// `wait_for_dependency`'s expired arm through a command requires the dependency to become
    /// `Expired` in the window between being scheduled and being waited on: scheduling evicts and
    /// recomputes an already-expired dependency, and a dependency that is `Ready` when waited on
    /// returns immediately. That window is a race, not something a gate can open — a gate placed
    /// after the dependency read (as `test_dependency_expiring_during_parent_evaluation_is_allowed`
    /// does) proves the parent *completes*, not that it goes stale. So the flag is set here through
    /// its real production caller, `AssetManager::wait_for_dependency`, and the evaluation then
    /// runs normally. See `STALE-DEPENDENCY-PATH-HAS-NO-END-TO-END-TEST`.
    #[tokio::test]
    async fn keyed_stale_dependency_is_stored_expired() -> Result<(), Box<dyn std::error::Error>> {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        let cmd = CommandKey::new_name("sd_value");
        env.command_registry
            .register_command(cmd, |_, _, _| Ok(Value::from("computed")))?;
        let store = crate::store::AsyncMemoryStore::new(&Key::new());
        env.with_async_store(Box::new(store));
        let envref = env.to_ref();

        let key = parse_key("p.txt")?;
        let mut asset_data = AssetData::<SimpleEnvironment<Value>>::new(
            9701,
            parse_query("sd_value")?.into(),
            Some(key.clone()),
            envref.clone(),
        );
        // Save synchronously: the store is read right after `run` returns, and a background
        // save is not awaited by the run.
        asset_data.save_in_background = false;
        let asset = asset_data.to_ref();

        // A dependency that is expired but has retained its value — the case
        // `wait_for_dependency` is documented to use rather than recompute.
        let dep = AssetData::<SimpleEnvironment<Value>>::new(
            9702,
            parse_query("dep")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        dep.set_value(Value::from("stale input")).await?;
        dep.set_status(Status::Expired).await?;

        // The production caller. This is what sets `stale_dependency`.
        let stale = envref
            .get_asset_manager()
            .wait_for_dependency(&asset, &dep)
            .await?;
        assert_eq!(stale.try_into_string()?, "stale input");

        asset.run(None).await?;

        // Asserted first so a setup that failed to set the flag fails here, loudly, rather than
        // in the store assertion where it would look like the fix had regressed.
        assert_eq!(
            asset.status().await,
            Status::Expired,
            "an asset that used a stale dependency must finish Expired"
        );

        // THE ASSERTION. Before the fix this reads Ready.
        let (_bytes, stored) = envref.get_async_store().get(&key).await?;
        assert_eq!(
            stored.status(),
            Status::Expired,
            "the store must agree with the manager; it held Ready before this fix"
        );
        Ok(())
    }

    /// U1 — the branch must not over-trigger.
    #[tokio::test]
    async fn finalize_without_stale_dependency_is_ready() {
        let asset = stale_dep_fixture(9601, false, false).await;
        asset.finalize_status_with_version(None).await;
        assert_eq!(asset.status().await, Status::Ready);
        let lock = asset.data.read().await;
        assert_eq!(lock.metadata.status(), Status::Ready);
    }

    /// U2 — the metadata half is the defect. A field-only write would pass the first assertion
    /// and fail the second, and the store follows the second.
    #[tokio::test]
    async fn finalize_with_stale_dependency_is_expired_in_metadata_too() {
        let asset = stale_dep_fixture(9602, true, false).await;
        asset.finalize_status_with_version(None).await;
        assert_eq!(asset.status().await, Status::Expired);
        let lock = asset.data.read().await;
        assert_eq!(
            lock.metadata.status(),
            Status::Expired,
            "metadata is what save_to_store persists; memory and store disagreeing was the bug"
        );
    }

    /// U3 — the reason is in metadata when finalization returns, so it reaches the store with the
    /// status. It used to be added after the write, leaving the stored metadata with neither.
    #[tokio::test]
    async fn finalize_records_the_reason_before_persistence() {
        let asset = stale_dep_fixture(9603, true, false).await;
        asset.finalize_status_with_version(None).await;
        let lock = asset.data.read().await;
        let Metadata::MetadataRecord(ref mr) = lock.metadata else {
            panic!("expected a MetadataRecord");
        };
        // Wording from `ExpiryReason::log_entry` since the dependency-audit design's Step 4: the
        // log line and the structured reason are written together by `record_expiry`.
        assert!(
            mr.log.iter().any(|e| e.kind == LogEntryKind::Warning
                && e.message
                    .contains("it was evaluated with the expired value of -R/stale/input.csv")),
            "the reason must be recorded in the same locked decision as the status"
        );
        assert_eq!(
            lock.metadata.expiry_reason(),
            Some(ExpiryReason::Direct {
                cause: ExpiryCause::StaleDependency {
                    dependency: DependencyKey::new("-R/stale/input.csv"),
                },
            })
        );
    }

    /// U4 — volatility wins. A volatile result is never reused, so `Expired` would add nothing and
    /// would erase the fact that it was volatile.
    #[tokio::test]
    async fn finalize_volatile_wins_over_stale_dependency() {
        let asset = stale_dep_fixture(9604, true, true).await;
        asset.finalize_status_with_version(None).await;
        assert_eq!(asset.status().await, Status::Volatile);
    }

    /// U5 — the error arm is untouched by the new input.
    #[tokio::test]
    async fn finalize_without_data_is_error_regardless_of_flag() {
        let asset = stale_dep_fixture(9605, true, false).await;
        {
            let mut lock = asset.data.write().await;
            lock.data = None;
        }
        asset.finalize_status_with_version(None).await;
        assert_eq!(asset.status().await, Status::Error);
    }

    /// U6 — `try_to_set_ready` is the wrapper `finish_run_with_result` calls for a run that
    /// finished without `evaluate` finalizing. It gains the rule deliberately, and free: that
    /// path does not persist, so there is no ordering cost.
    #[tokio::test]
    async fn finish_run_fallback_finalizes_with_the_same_rule() {
        let asset = stale_dep_fixture(9606, true, false).await;
        asset.try_to_set_ready().await;
        assert_eq!(asset.status().await, Status::Expired);
    }

    /// U7 — the `Expired` arm mirrors the `Ready` arm's expiration handling, which
    /// `finish_run_with_result` reads when deciding whether to schedule expiration.
    #[tokio::test]
    async fn finalize_expiration_time_agrees_across_arms() {
        let ready = stale_dep_fixture(9607, false, false).await;
        let stale = stale_dep_fixture(9608, true, false).await;
        ready.finalize_status_with_version(None).await;
        stale.finalize_status_with_version(None).await;
        assert_eq!(
            ready.data.read().await.expiration_time,
            stale.data.read().await.expiration_time,
            "identical metadata must yield identical expiration handling in both arms"
        );
    }

    /// U8 — staleness is a claim about freshness, not about content. Two evaluations producing
    /// identical bytes must carry identical versions whether or not a dependency expired, or every
    /// stale-dependency asset becomes a permanent cascade source.
    #[tokio::test]
    async fn finalize_does_not_alter_the_prepared_version() {
        let version = Version::from_bytes(b"value");
        let asset = stale_dep_fixture(9609, true, false).await;
        asset
            .finalize_status_with_version(Some(PreparedVersion {
                binary: None,
                version,
                serialization_error: None,
            }))
            .await;
        assert_eq!(asset.status().await, Status::Expired);
        assert_eq!(
            asset.data.read().await.metadata.version(),
            Some(version),
            "the stale-dependency branch must not touch the prepared version"
        );
    }

    /// U4 — the claim that extracting the classifier changes no state-read behaviour.
    /// Asserts the behaviour *class* for every status, not merely that something is returned.
    #[tokio::test]
    async fn test_poll_state_agrees_with_read_exposure() {
        let envref = test_envref();
        for (i, status) in ALL_STATUSES.into_iter().enumerate() {
            let d = asset_with_binary(9200 + i as u64, status, true, envref.clone());
            match status.read_exposure() {
                ReadExposure::Value => {
                    let st = d.poll_state().expect("Value exposure must yield a state");
                    assert!(!st.is_none(), "{:?} must carry a value", status);
                }
                ReadExposure::MetadataOnly => {
                    let st = d.poll_state().expect("MetadataOnly must yield a state");
                    assert!(st.is_none(), "{:?} must carry no value", status);
                }
                ReadExposure::Expired | ReadExposure::Pending => {
                    assert!(d.poll_state().is_none(), "{:?} must be hidden", status);
                }
            }
        }
    }

    /// Directory's "dir" type identifier survives the MetadataOnly arm's inner match.
    #[tokio::test]
    async fn test_poll_state_directory_keeps_dir_type_identifier() {
        let envref = test_envref();
        let d = asset_with_binary(9210, Status::Directory, false, envref.clone());
        let st = d
            .poll_state()
            .expect("Directory yields a metadata-only state");
        // The identifier is stamped on the METADATA; `State::type_identifier` reports the value's,
        // which is `none` for every metadata-only state.
        assert_eq!(
            st.metadata.type_identifier().unwrap_or_default(),
            "dir",
            "Directory must keep its type identifier through the MetadataOnly arm"
        );

        // Error and Cancelled deliberately do not stamp one.
        let e = asset_with_binary(9211, Status::Error, false, envref.clone());
        let st = e.poll_state().expect("Error yields a metadata-only state");
        assert_ne!(st.metadata.type_identifier().unwrap_or_default(), "dir");
    }

    /// U5 — poll_binary exposes bytes only for Value exposure. This is the bug fix.
    #[tokio::test]
    async fn test_poll_binary_is_gated_by_status() {
        let envref = test_envref();
        for (i, status) in ALL_STATUSES.into_iter().enumerate() {
            let d = asset_with_binary(9220 + i as u64, status, true, envref.clone());
            match status.read_exposure() {
                ReadExposure::Value => assert!(
                    d.poll_binary().is_some(),
                    "{:?} must expose cached bytes",
                    status
                ),
                ReadExposure::MetadataOnly | ReadExposure::Expired | ReadExposure::Pending => {
                    assert!(
                        d.poll_binary().is_none(),
                        "{:?} must not expose cached bytes",
                        status
                    )
                }
            }
        }
    }

    /// U6 — poll_binary_any_status adds Expired and nothing else.
    #[tokio::test]
    async fn test_poll_binary_any_status_adds_only_expired() {
        let envref = test_envref();
        for (i, status) in ALL_STATUSES.into_iter().enumerate() {
            let d = asset_with_binary(9240 + i as u64, status, true, envref.clone());
            match status.read_exposure() {
                ReadExposure::Value | ReadExposure::Expired => assert!(
                    d.poll_binary_any_status().is_some(),
                    "{:?} must be recoverable",
                    status
                ),
                ReadExposure::MetadataOnly | ReadExposure::Pending => assert!(
                    d.poll_binary_any_status().is_none(),
                    "{:?} has nothing to recover",
                    status
                ),
            }
        }
    }

    /// U7 — binary_unchecked is status-blind. This is its whole contract, and what keeps
    /// persistence independent of the read gate.
    #[tokio::test]
    async fn test_binary_unchecked_is_status_blind() {
        let envref = test_envref();
        for (i, status) in ALL_STATUSES.into_iter().enumerate() {
            let d = asset_with_binary(9260 + i as u64, status, true, envref.clone());
            let (bytes, _) = d
                .binary_unchecked()
                .unwrap_or_else(|| panic!("binary_unchecked must yield bytes for {:?}", status));
            assert_eq!(bytes.as_ref().as_slice(), b"bytes that must not escape");
        }
    }

    /// Example 1 — an expired asset with cached bytes hides them from every normal read,
    /// while the bytes remain recoverable.
    #[tokio::test]
    async fn test_expired_asset_hides_cached_binary() -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();
        let assetref = asset_with_binary(9280, Status::Ready, true, envref.clone()).to_ref();
        assert!(
            assetref.poll_binary().await.is_some(),
            "precondition: bytes are cached and visible while Ready"
        );

        assetref.expire().await?;
        assert_eq!(assetref.status().await, Status::Expired);

        assert!(
            assetref.poll_binary().await.is_none(),
            "poll_binary must hide expired bytes"
        );
        assert!(
            assetref.try_poll_binary().is_none(),
            "try_poll_binary must hide expired bytes"
        );
        assert!(
            assetref.poll_state().await.is_none(),
            "state reads unchanged: still hidden"
        );

        let err = assetref
            .get_binary()
            .await
            .expect_err("get_binary must fail when expired");
        assert!(err.to_string().to_lowercase().contains("expired"));

        // Hidden, not dropped.
        let (recovered, _) = assetref
            .poll_binary_any_status()
            .await
            .ok_or("retained bytes must remain reachable")?;
        assert_eq!(recovered.as_ref().as_slice(), b"bytes that must not escape");
        Ok(())
    }

    /// U9 — `get` gets the same pre-wait check, so it errors instead of blocking forever.
    /// The timeout is the assertion: before this change the test hangs rather than fails.
    #[tokio::test]
    async fn test_get_on_expired_errors_instead_of_blocking(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();
        let assetref = asset_with_binary(9290, Status::Ready, true, envref.clone()).to_ref();
        assetref.expire().await?;

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), assetref.get()).await;
        let result =
            outcome.map_err(|_| "get() blocked on an expired asset instead of erroring")?;
        assert!(result.is_err(), "get() on Expired must return Err");
        Ok(())
    }

    /// Example 2 / U11 — recovery works whether or not bytes were ever cached.
    /// Every other test here reaches Expired via a populated `binary`; this one does not,
    /// which is the case a strict alias implementation would have failed.
    #[tokio::test]
    async fn test_binary_recovery_serializes_when_nothing_cached(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();
        let key = parse_key("gate/retained_no_bytes.txt")?;
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(9300, key.clone().into(), Some(key.clone()), envref.clone());
        d.data = Some(Arc::new(Value::from("recoverable")));
        d.binary = None; // never serialized — the common case
        d.status = Status::Expired;
        let assetref = d.to_ref();

        // The poll-level recovery honestly reports "nothing cached".
        assert!(assetref.poll_binary_any_status().await.is_none());

        // The get-level recovery materialises it.
        let (bytes, _) = assetref
            .get_binary_any_status()
            .await?
            .ok_or("retained expired data must be recoverable as binary")?;
        assert_eq!(bytes.as_ref().as_slice(), b"recoverable");

        // State and binary recovery must agree about whether anything is there.
        assert!(assetref.poll_state_any_status().await.is_some());
        Ok(())
    }

    /// U8 / Example 3 — the statuses with no valid binary, and where their error comes from.
    #[tokio::test]
    async fn test_get_binary_error_identity() -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();

        // Error: reuses the asset's own recorded failure.
        // Failed while in flight: a finished asset is never failed afterwards.
        let failed = asset_with_binary(9310, Status::Processing, true, envref.clone()).to_ref();
        failed
            .fail_asset(Error::general_error("recipe blew up".to_owned()))
            .await?;
        assert_eq!(failed.status().await, Status::Error);
        let err = failed
            .get_binary()
            .await
            .expect_err("Error must not yield bytes");
        assert!(
            err.to_string().contains("recipe blew up"),
            "must reuse the recorded failure, got: {}",
            err
        );
        assert!(failed.poll_binary().await.is_none());
        assert!(
            failed.poll_state().await.is_some(),
            "poll_state unchanged: metadata-only state"
        );

        // Cancelled: records no error, so one is constructed.
        let cancelled = asset_with_binary(9311, Status::Cancelled, true, envref.clone()).to_ref();
        let err = cancelled
            .get_binary()
            .await
            .expect_err("Cancelled must not yield bytes");
        assert!(err.to_string().to_lowercase().contains("cancel"));
        assert!(cancelled.poll_binary().await.is_none());
        assert!(cancelled.poll_state().await.is_some());

        // Directory: likewise constructed.
        let dir = asset_with_binary(9312, Status::Directory, false, envref.clone()).to_ref();
        let err = dir
            .get_binary()
            .await
            .expect_err("Directory must not yield bytes");
        assert!(err.to_string().to_lowercase().contains("director"));
        assert!(dir.poll_binary().await.is_none());
        assert!(dir.poll_state().await.is_some());
        Ok(())
    }

    /// The `MetadataOnly` and `Pending` rows of `get_binary_any_status`, which the first pass
    /// through the suite left unasserted — every other test reaches recovery through a status
    /// that *has* a binary form.
    ///
    /// These statuses have no binary representation at all, so recovery must report absence
    /// rather than serialize the metadata-only sentinel `poll_state_any_status` returns for them.
    /// Serializing it fails two different ways: `Error` surfaces its recorded value error as if
    /// serialization had broken, and `Cancelled`/`Directory` have no value error, so they
    /// fabricate bytes out of a `none` value.
    #[tokio::test]
    async fn test_binary_recovery_declines_statuses_with_no_binary(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();
        for (i, status) in ALL_STATUSES.into_iter().enumerate() {
            match status.read_exposure() {
                ReadExposure::MetadataOnly | ReadExposure::Pending => {}
                ReadExposure::Value | ReadExposure::Expired => continue,
            }
            // A retained value but no cached bytes: the shape that would tempt serialization.
            let key = parse_key("gate/no_binary_form.txt")?;
            let mut d = AssetData::<SimpleEnvironment<Value>>::new(
                9340 + i as u64,
                key.clone().into(),
                Some(key.clone()),
                envref.clone(),
            );
            d.data = Some(Arc::new(Value::from("not serializable via this path")));
            d.binary = None;
            d.status = status;
            let assetref = d.to_ref();

            assert!(
                assetref.get_binary_any_status().await?.is_none(),
                "{:?} has no binary representation; recovery must report absence, not serialize",
                status
            );
        }
        Ok(())
    }

    /// U10 — the gate is not "binary required": a Value-exposure asset with no cached bytes
    /// still yields bytes, by serializing on demand.
    #[tokio::test]
    async fn test_get_binary_serializes_when_nothing_cached(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = test_envref();
        let key = parse_key("gate/value_no_bytes.txt")?;
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(9320, key.clone().into(), Some(key.clone()), envref.clone());
        d.data = Some(Arc::new(Value::from("serialize me")));
        d.binary = None;
        d.status = Status::Ready;
        let assetref = d.to_ref();

        assert!(assetref.poll_binary().await.is_none());
        let (bytes, _) = assetref.get_binary().await?;
        assert_eq!(bytes.as_ref().as_slice(), b"serialize me");
        Ok(())
    }

    /// I1 — persistence must not regress. `save_to_store` runs at statuses the read gate hides
    /// (`AssetRef::set_state` persists with whatever status the caller supplied), so it must use
    /// the status-blind accessor. Before Part B of Step 3 this test fails with
    /// "Failed to obtain binary value for storing".
    #[tokio::test]
    async fn test_persistence_works_at_non_value_status() -> Result<(), Box<dyn std::error::Error>>
    {
        let key = parse_key("gate/persist_at_storing.txt")?;
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let store = envref.get_async_store();

        let mut d =
            AssetData::<SimpleEnvironment<Value>>::new(9330, key.clone().into(), Some(key.clone()), envref.clone());
        d.binary = Some(Arc::new(b"persist me anyway".to_vec()));
        d.status = Status::Storing; // Pending exposure: hidden from every normal read
        let assetref = d.to_ref();

        assert!(
            assetref.poll_binary().await.is_none(),
            "precondition: the read gate hides these bytes"
        );

        assert_eq!(assetref.save_to_store().await?, SaveOutcome::Written);

        assert!(store.contains(&key).await?);
        let (stored, _) = store.get(&key).await?;
        assert_eq!(stored, b"persist me anyway");
        Ok(())
    }

    /// A keyed asset holding bytes, in status `Cancelled`, in a memory-store environment.
    fn cancelled_keyed_asset(
        id: u64,
        key: &Key,
    ) -> (EnvRef<SimpleEnvironment<Value>>, AssetRef<SimpleEnvironment<Value>>) {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(
            id,
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        d.binary = Some(Arc::new(b"never written".to_vec()));
        d.data = Some(Arc::new(Value::from("never written")));
        d.status = Status::Cancelled;
        d.save_in_background = false;
        (envref, d.to_ref())
    }

    /// A write skipped because the asset is `Cancelled` is recorded as no attempt (`None`), not
    /// `Persisted`, and no error is recorded. The check *inside* `save_to_store` is the one that
    /// fires.
    #[tokio::test]
    async fn cancelled_asset_save_is_recorded_as_no_attempt() -> Result<(), Box<dyn std::error::Error>>
    {
        let key = parse_key("gate/cancelled.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9331, &key);
        assetref.persist_with_status_tracking(false).await;
        assert_eq!(assetref.persistence_status().await, PersistenceStatus::None);
        assert!(assetref.data.read().await.last_persistence_error.is_none());
        assert!(!envref.get_async_store().contains(&key).await?);
        Ok(())
    }

    #[tokio::test]
    async fn save_to_store_reports_skipped_when_cancelled() -> Result<(), Box<dyn std::error::Error>>
    {
        let key = parse_key("gate/cancelled_direct.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9332, &key);
        assert_eq!(assetref.save_to_store().await?, SaveOutcome::Skipped);
        assert!(!envref.get_async_store().contains(&key).await?);
        Ok(())
    }

    #[tokio::test]
    async fn save_to_store_reports_written_on_success() -> Result<(), Box<dyn std::error::Error>> {
        let key = parse_key("gate/written.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9333, &key);
        assetref.data.write().await.status = Status::Ready;
        assetref.persist_with_status_tracking(false).await;
        assert_eq!(
            assetref.persistence_status().await,
            PersistenceStatus::Persisted
        );
        assert_eq!(
            envref.get_async_store().get_bytes(&key).await?,
            b"never written".to_vec()
        );
        Ok(())
    }

    /// A finished asset replaced before its value write starts writes nothing: the write that
    /// starts later is skipped, so it cannot revive the old value under the replacement
    /// (`specs/design/replaced-asset-write-gate/`).
    #[tokio::test]
    async fn save_to_store_skips_after_replacement_of_a_finished_asset(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let key = parse_key("gate/replaced_ready.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9336, &key);
        assetref.data.write().await.status = Status::Ready;
        assetref.cancel_for_replacement().await?;
        assert_eq!(assetref.save_to_store().await?, SaveOutcome::Skipped);
        assetref.persist_with_status_tracking(false).await;
        assert_eq!(assetref.persistence_status().await, PersistenceStatus::None);
        assert!(!envref.get_async_store().contains(&key).await?);
        assert_eq!(assetref.status().await, Status::Ready);
        Ok(())
    }

    /// `close` waits for a value write holding the gate, and a write starting after it is
    /// refused.
    #[tokio::test]
    async fn metadata_saver_close_waits_for_a_value_write() {
        let saver = Arc::new(MetadataSaver::new(std::time::Duration::from_millis(100)));
        let gate = saver.begin_value_write().await;
        assert!(gate.is_some(), "an open saver grants the gate");
        let closing = {
            let saver = saver.clone();
            tokio::spawn(async move { saver.close().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!closing.is_finished(), "close returned during the write");
        drop(gate);
        tokio::time::timeout(std::time::Duration::from_secs(5), closing)
            .await
            .expect("close finishes once the write ends")
            .expect("close task");
        assert!(saver.begin_value_write().await.is_none());
    }

    /// `stored: false` in the metadata snapshot is a skip too, even when the caller did not
    /// check it first.
    #[tokio::test]
    async fn stored_false_metadata_snapshot_is_skipped() -> Result<(), Box<dyn std::error::Error>> {
        let key = parse_key("gate/not_stored.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9334, &key);
        {
            let mut lock = assetref.data.write().await;
            lock.status = Status::Ready;
            if let Metadata::MetadataRecord(record) = &mut lock.metadata {
                record.stored = Some(false);
            }
        }
        assert_eq!(assetref.save_to_store().await?, SaveOutcome::Skipped);
        assert!(!envref.get_async_store().contains(&key).await?);
        Ok(())
    }

    /// After a cancelled save, `to_override` takes the non-`Persisted` branch. The asset is no
    /// longer cancelled — it is an `Override` — so the retried persist writes a complete entry,
    /// value and metadata, never a metadata-only one.
    #[tokio::test]
    async fn to_override_after_cancelled_save_writes_no_metadata_only_entry(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let key = parse_key("gate/override_cancelled.txt")?;
        let (envref, assetref) = cancelled_keyed_asset(9335, &key);
        assetref.persist_with_status_tracking(false).await;
        let manager = envref.get_asset_manager();
        assert!(manager.try_insert_key_asset(&key, assetref.clone()).await);
        assert_eq!(assetref.persistence_status().await, PersistenceStatus::None);
        let _ = manager.to_override(&key).await;
        let (_, metadata) = envref.get_async_store().get(&key).await?;
        assert_eq!(metadata.status(), Status::Override);
        Ok(())
    }

    // ==================================================================================
    // Keyed-recipe ownership — `owned_key_asset`, `remove_key_asset_if`
    //
    // See `specs/design/keyed-recipe-ownership/`. The property these protect is that
    // asking *who owns a key* never evaluates anything: `evaluate_recipe` asks it about
    // the key it is itself evaluating, so an evaluating answer recurses forever.
    // ==================================================================================

    /// Environment whose `counted.txt` recipe runs a command that counts its own calls.
    ///
    /// The counter is per-environment rather than a `static`, so these tests do not
    /// interfere when the harness runs them in parallel.
    #[tokio::test]
    async fn bound_key_candidate_uses_immutable_original_query() {
        let envref = ImmediateEnvironment::<Value>::new().to_ref();
        let original = parse_key("bound/original.txt").expect("original key");
        let replacement = parse_key("provider/replacement.txt").expect("replacement key");
        let asset = AssetRef::new_from_recipe(1, original.clone().into(), Some(original.clone()), envref);

        {
            let mut data = asset.data.write().await;
            data.recipe = replacement.into();
        }

        assert_eq!(asset.bound_key_candidate().await, Some(original));
    }

    async fn ownership_env() -> (EnvRef<SimpleEnvironment<Value>>, Arc<AtomicUsize>) {
        use crate::context::Environment;
        use crate::recipes::DefaultRecipeProvider;

        let calls = Arc::new(AtomicUsize::new(0));
        let store = AsyncMemoryStore::new(&parse_key("").expect("root key"));
        store
            .set(
                &parse_key("recipes.yaml").expect("recipes key"),
                b"recipes:\n  - query: counted/counted.txt\n",
                &Metadata::new(),
            )
            .await
            .expect("write recipes.yaml");

        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));

        let counter = calls.clone();
        env.command_registry
            .register_command(CommandKey::new_name("counted"), move |_, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(Value::from("counted"))
            })
            .expect("register counted");

        (env.to_ref(), calls)
    }

    /// A volatile asset registered under `key`, which is a state the manager itself never
    /// creates — it is what a stale entry looks like after a result turns out volatile.
    async fn insert_volatile_asset(
        envref: &EnvRef<SimpleEnvironment<Value>>,
        key: &Key,
    ) -> AssetRef<SimpleEnvironment<Value>> {
        let manager = envref.get_asset_manager();
        let asset = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        {
            let mut data = asset.data.write().await;
            data.is_volatile = true;
        }
        assert!(manager.try_insert_key_asset(key, asset.clone()).await);
        asset
    }

    /// Asking for a version must not run the recipe, for the same reason asking who owns a key
    /// must not: an inline manager would recurse until the stack is gone.
    #[tokio::test]
    async fn version_never_evaluates() {
        let (envref, calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        assert_eq!(
            manager.version(&key).await.expect("version"),
            Version::unknown()
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "asking for a version must not evaluate a recipe"
        );
    }

    #[tokio::test]
    async fn version_of_absent_key_is_unknown() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("nothing-here.txt").expect("key");

        assert_eq!(
            manager.version(&key).await.expect("absent is not an error"),
            Version::unknown(),
            "an absent key is Ok(unknown), never Err — a store failure must stay distinguishable"
        );
    }

    /// A store that cannot answer is not a key without a version: `Err`, never `unknown`.
    #[tokio::test]
    async fn store_error_is_not_unknown() {
        struct UnreadableStore;

        #[async_trait]
        impl AsyncStore for UnreadableStore {
            async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
                Err(Error::key_not_found(key))
            }

            async fn set_metadata(&self, _key: &Key, _metadata: &Metadata) -> Result<(), Error> {
                Ok(())
            }

            async fn contains(&self, key: &Key) -> Result<bool, Error> {
                Err(Error::key_read_error(key, "UnreadableStore", "intentional failure"))
            }
        }

        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(UnreadableStore));
        let envref = env.to_ref();
        let key = parse_key("unreadable.txt").expect("key");

        let result = envref.get_asset_manager().version(&key).await;

        assert!(result.is_err(), "a store failure must stay an error: {result:?}");
    }

    #[test]
    fn audit_finding_new_and_report_default_assignment() {
        let dependency = crate::metadata::DependencyKey::new("-R/a.txt");
        let dependent = crate::metadata::DependencyKey::new("-R/b.txt");
        let finding = AuditFinding::new(
            dependency.clone(),
            dependent.clone(),
            Version::new(1),
            Version::unknown(),
        );
        assert_eq!(finding.dependency, dependency);
        assert_eq!(finding.dependent, dependent);
        assert_eq!(finding.expected, Version::new(1));
        assert_eq!(finding.found, Version::unknown());

        // `#[non_exhaustive]` forbids a struct literal outside the crate, so callers start from
        // `default()` and assign fields.
        let mut report = AuditReport::default();
        assert!(report.checked.is_empty() && report.expired.is_empty() && report.findings.is_empty());
        report.checked.push(dependency);
        report.findings.push(finding.clone());
        assert_eq!(report.findings, vec![finding]);
        assert_eq!(AuditMode::default(), AuditMode::Expire);
    }

    #[tokio::test]
    async fn version_of_a_live_asset_is_its_metadata_version() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");
        let asset = manager.get(&key).await.expect("get");
        asset.get().await.expect("evaluate");

        {
            let mut data = asset.data.write().await;
            data.metadata
                .set_version(Some(Version::new(4242)))
                .expect("set version");
        }

        assert_eq!(
            manager.version(&key).await.expect("version"),
            Version::new(4242)
        );
    }

    /// A live asset with no version yet must not shadow the durable answer, or a dependent whose
    /// dependency is merely being recomputed would be read as depending on nothing durable.
    #[tokio::test]
    async fn version_of_a_mid_evaluation_asset_falls_through_to_the_store() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        let mut stored = MetadataRecord::new();
        stored.version = Some(Version::new(77));
        stored.type_identifier = "text".to_string();
        envref
            .get_async_store()
            .set(&key, b"counted", &Metadata::MetadataRecord(stored))
            .await
            .expect("seed store");

        // A registered asset that has not produced a version yet.
        let asset = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        assert!(manager.try_insert_key_asset(&key, asset).await);

        assert_eq!(
            manager.version(&key).await.expect("version"),
            Version::new(77),
            "fall through to the store rather than reporting no durable version"
        );
    }

    /// T10 — the property the whole design rests on: the ownership query must not evaluate.
    ///
    /// Asserted with a call counter, before and after the key is registered. A future
    /// "simplification" of `owned_key_asset` back into `get` fails here, and the message
    /// says why that matters.
    #[tokio::test]
    async fn owned_key_asset_does_not_evaluate() {
        let (envref, calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        assert!(
            manager.owned_key_asset(&key).await.is_none(),
            "nothing is registered before the first request"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "asking who owns a key must not evaluate its recipe"
        );

        manager
            .get(&key)
            .await
            .expect("get")
            .get()
            .await
            .expect("value");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "precondition: evaluated once"
        );

        assert!(manager.owned_key_asset(&key).await.is_some());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the ownership query must not re-run the recipe either"
        );
    }

    /// T7 — a registered key reports its own asset as the owner.
    #[tokio::test]
    async fn owned_key_asset_returns_registered_owner() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        let asset = manager.get(&key).await.expect("get");
        let owner = manager.owned_key_asset(&key).await.expect("an owner");
        assert_eq!(owner.id(), asset.id());
    }

    /// T8 — an unregistered key has no owner, and that is an answer rather than an error.
    #[tokio::test]
    async fn owned_key_asset_none_when_unregistered() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        assert!(manager
            .owned_key_asset(&parse_key("never/requested.txt").expect("key"))
            .await
            .is_none());
    }

    /// T9 — a volatile entry is not an owner, and is evicted on the way out.
    ///
    /// This is what makes `None` mean "evaluate it yourself" for a volatile keyed recipe,
    /// which is `VOLATILE-KEYED-RECIPE-SELF-DELEGATION`.
    #[tokio::test]
    async fn owned_key_asset_evicts_volatile_entry() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");
        let volatile = insert_volatile_asset(&envref, &key).await;

        assert!(
            manager.owned_key_asset(&key).await.is_none(),
            "a volatile asset is never an owner"
        );
        assert!(
            manager.lookup_key_asset(&key).is_none(),
            "and it is removed rather than left to be found again"
        );
        assert!(
            volatile.is_volatile().await,
            "sanity: it really was volatile"
        );
    }

    /// `cancel-point-of-no-return`: a committed run is not dropped by a request until reopened.
    #[tokio::test]
    async fn cancellation_request_commit_gates_requested() {
        let request = CancellationRequest::new();
        request.request(Error::general_error("cancel".to_string()));
        request.commit();
        let mut requested = Box::pin(request.requested());
        assert!(
            futures::poll!(requested.as_mut()).is_pending(),
            "a committed run ignores the request"
        );
        assert!(request.is_requested(), "the request is kept, not dropped");
        request.reopen();
        assert!(
            futures::poll!(requested.as_mut()).is_ready(),
            "reopening applies the pending request"
        );
        request.clear();
        assert!(!request.is_requested());
    }

    /// Every temporary asset gets its own id from the manager, never `0`
    /// (`specs/design/temporary-asset-unique-id/`, AC-1, AC-2).
    #[tokio::test]
    async fn temporary_assets_have_distinct_ids() {
        async fn check<E: Environment<Value = Value>>(envref: EnvRef<E>, name: &str) {
            let manager = envref.get_asset_manager();
            let before = manager.next_id_for_asset();
            let a = AssetRef::new_temporary(envref.clone());
            let b = AssetData::new_temporary(envref.clone()).to_ref();
            let c = manager.create_temporary_asset();
            let ids = [before, a.id(), b.id(), c.id()];
            assert!(
                !ids.contains(&0),
                "{name}: no temporary asset has id 0: {ids:?}"
            );
            let unique: std::collections::BTreeSet<u64> = ids.iter().copied().collect();
            assert_eq!(
                unique.len(),
                ids.len(),
                "{name}: ids must be distinct: {ids:?}"
            );
        }
        check(
            SimpleEnvironment::<Value>::new().to_ref(),
            "SimpleEnvironment",
        )
        .await;
        check(
            ImmediateEnvironment::<Value>::new().to_ref(),
            "ImmediateEnvironment",
        )
        .await;
    }

    /// `set_volatile_during_run` records volatility on the asset itself — the flag and the
    /// metadata — and logs the reason once (`specs/design/runtime-volatility/`, AC-7, AC-9).
    #[tokio::test]
    async fn set_volatile_during_run_marks_metadata_once() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let asset = AssetRef::new_temporary(envref.clone());
        asset
            .set_volatile_during_run("first reason")
            .await
            .expect("first");
        asset
            .set_volatile_during_run("second reason")
            .await
            .expect("second");
        let lock = asset.data.read().await;
        assert!(lock.is_volatile, "the asset flag is set");
        assert!(lock.metadata.is_volatile(), "the metadata flag is set");
        let entries: Vec<String> = lock
            .metadata
            .metadata_record()
            .expect("record")
            .log
            .iter()
            .filter(|e| e.message.starts_with("Volatile:"))
            .map(|e| e.message.clone())
            .collect();
        assert_eq!(entries, vec!["Volatile: first reason".to_string()]);
    }

    /// T12 — an asset that turns out volatile is used once, then dropped from the key map.
    ///
    /// The recipe is not volatile, so the manager registers the asset as normal; volatility
    /// is discovered on the *result*. `try_to_set_ready` reaches that state from a metadata
    /// expiry a command sets during evaluation, which no registration-time check can predict
    /// — here it is set directly, so the test pins the eviction rule rather than the expiry
    /// machinery that leads to it.
    ///
    /// Without the eviction the second `get` returns the same asset forever:
    /// `Status::Volatile.is_finished()` is true, and the expiry re-check only fires for
    /// `Status::Ready`.
    ///
    /// The command counter is deliberately not asserted here. This key's value was persisted
    /// with `Status::Ready` before the flag was flipped, so the replacement asset fast-tracks
    /// it from the store rather than re-running the recipe — correct, and the store's gate
    /// doing its job. `volatile_keyed_recipe_recomputes_every_time` covers the genuine case,
    /// where the stored copy carries `Status::Volatile` and `try_fast_track` refuses it.
    #[tokio::test]
    async fn runtime_volatile_asset_is_evicted_from_key_map() {
        let (envref, calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        let first = manager.get(&key).await.expect("first get");
        assert_eq!(
            first
                .get()
                .await
                .expect("value")
                .try_into_string()
                .expect("string"),
            "counted",
            "the caller that computed the value still receives it"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // The result turns out volatile.
        {
            let mut data = first.data.write().await;
            data.is_volatile = true;
            data.status = Status::Volatile;
        }

        let second = manager.get(&key).await.expect("second get");
        assert_ne!(
            second.id(),
            first.id(),
            "a volatile asset must not be served from the key map"
        );
        assert!(
            !second.is_volatile().await,
            "and the replacement is a fresh, non-volatile asset"
        );
        assert_eq!(
            second
                .get()
                .await
                .expect("value")
                .try_into_string()
                .expect("string"),
            "counted"
        );
    }

    /// A genuinely volatile keyed recipe recomputes on every request.
    ///
    /// This is the user-visible half of "used once, never reused", and unlike T12 the command
    /// counter is meaningful: a volatile result persists with `Status::Volatile`, which
    /// `try_fast_track` refuses, so nothing short-circuits the second evaluation.
    #[tokio::test]
    async fn volatile_keyed_recipe_recomputes_every_time() {
        use crate::context::Environment;
        use crate::recipes::DefaultRecipeProvider;

        let calls = Arc::new(AtomicUsize::new(0));
        let store = AsyncMemoryStore::new(&parse_key("").expect("root key"));
        store
            .set(
                &parse_key("recipes.yaml").expect("recipes key"),
                b"recipes:\n  - query: vol_counted/vol.txt\n",
                &Metadata::new(),
            )
            .await
            .expect("write recipes.yaml");

        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));
        let counter = calls.clone();
        env.command_registry
            .register_command(CommandKey::new_name("vol_counted"), move |_, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(Value::from("vol"))
            })
            .expect("register vol_counted")
            .volatile = true;

        let envref = env.to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("vol.txt").expect("key");

        for expected in 1..=2 {
            let asset = manager.get(&key).await.expect("get");
            assert_eq!(
                asset
                    .get()
                    .await
                    .expect("value")
                    .try_into_string()
                    .expect("string"),
                "vol"
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                expected,
                "a volatile recipe must run again on request {expected}"
            );
        }
    }

    /// T12 on the inline manager, whose key map is a plain `HashMap` behind a `std::Mutex`
    /// rather than `scc` — a separate eviction site with the same rule.
    #[tokio::test]
    async fn runtime_volatile_asset_is_evicted_from_key_map_immediate() {
        use crate::context::{Environment, ImmediateEnvironment};
        use crate::recipes::DefaultRecipeProvider;

        let calls = Arc::new(AtomicUsize::new(0));
        let store = AsyncMemoryStore::new(&parse_key("").expect("root key"));
        store
            .set(
                &parse_key("recipes.yaml").expect("recipes key"),
                b"recipes:\n  - query: counted/counted.txt\n",
                &Metadata::new(),
            )
            .await
            .expect("write recipes.yaml");

        let mut env: ImmediateEnvironment<Value> = ImmediateEnvironment::new();
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));
        let counter = calls.clone();
        env.command_registry
            .register_command(CommandKey::new_name("counted"), move |_, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(Value::from("counted"))
            })
            .expect("register counted");

        let envref = env.to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        let first = manager.get(&key).await.expect("first get");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        {
            let mut data = first.data.write().await;
            data.is_volatile = true;
            data.status = Status::Volatile;
        }

        let second = manager.get(&key).await.expect("second get");
        assert_ne!(second.id(), first.id());
        assert!(!second.is_volatile().await);
        assert_eq!(
            second
                .get()
                .await
                .expect("value")
                .try_into_string()
                .expect("string"),
            "counted"
        );
    }

    /// T14 — the same rule on the query map, which `get_query_asset` bypasses for volatile
    /// queries exactly as the keyed path does.
    #[tokio::test]
    async fn runtime_volatile_query_asset_is_recomputed() {
        let (envref, calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let query = parse_query("counted").expect("query");

        let first = manager.get_asset(&query).await.expect("first get_asset");
        first.get().await.expect("value");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        {
            let mut data = first.data.write().await;
            data.is_volatile = true;
            data.status = Status::Volatile;
        }

        let second = manager.get_asset(&query).await.expect("second get_asset");
        assert_ne!(
            second.id(),
            first.id(),
            "a volatile asset must not be served from the query map either"
        );
        // Awaited, because the queued manager returns before evaluation finishes. A query
        // asset is not a resource, so `try_fast_track` declines it and the recipe genuinely
        // re-runs — which makes the counter meaningful here in a way it is not for T12.
        second.get().await.expect("value");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// A failed keyed evaluation can be retried: the second request runs the command again
    /// rather than being refused or serving the first failure from cache.
    ///
    /// Written for a re-entrancy guard that was reverted (see
    /// `INLINE-PATH-LACKS-EXECUTE-ONCE`), and kept because the property is worth holding on
    /// its own — `Status::Error` is a stale-terminal state precisely so a transient failure
    /// does not poison a key.
    #[tokio::test]
    async fn failed_keyed_evaluation_is_retried() {
        use crate::context::{Environment, ImmediateEnvironment};
        use crate::recipes::DefaultRecipeProvider;

        let attempts = Arc::new(AtomicUsize::new(0));
        let store = AsyncMemoryStore::new(&parse_key("").expect("root key"));
        store
            .set(
                &parse_key("recipes.yaml").expect("recipes key"),
                b"recipes:\n  - query: boom/boom.txt\n",
                &Metadata::new(),
            )
            .await
            .expect("write recipes.yaml");

        let mut env: ImmediateEnvironment<Value> = ImmediateEnvironment::new();
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));
        let counter = attempts.clone();
        env.command_registry
            .register_command(CommandKey::new_name("boom"), move |_, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Err(Error::general_error("boom".to_string()))
            })
            .expect("register boom");

        let envref = env.to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("boom.txt").expect("key");

        // The inline manager runs during `get`, so a failing command surfaces there.
        for attempt in 1..=2 {
            let err = match manager.get(&key).await {
                Ok(asset) => asset
                    .get()
                    .await
                    .and_then(|state| state.value_state().map(|_| ()))
                    .expect_err("the command fails"),
                Err(e) => e,
            };
            assert_eq!(
                err.error_type,
                ErrorType::General,
                "attempt {attempt} must surface the command's own error: {err}"
            );
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "a failed evaluation must be retried, not cached"
        );
    }

    /// T11 — `remove_key_asset_if` will not evict a replacement.
    ///
    /// The race it closes: a caller looks the key up, releases the lock to await the
    /// volatility check, and by the time it removes, a different asset is registered.
    ///
    /// This asserts the *decision*, sequentially. That the decision and the removal are also
    /// **atomic** is structural rather than testable here — each manager performs both under
    /// one lock (`remove_if_async` on `scc`, one `Mutex` acquisition on the inline map). A
    /// test cannot pin that without racing threads and being flaky; the thing to preserve is
    /// the single lock, not this assertion.
    #[tokio::test]
    async fn remove_key_asset_if_respects_id() {
        let (envref, _calls) = ownership_env().await;
        let manager = envref.get_asset_manager();
        let key = parse_key("counted.txt").expect("key");

        let first = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        assert!(manager.try_insert_key_asset(&key, first.clone()).await);

        let second = AssetRef::new_from_recipe(
            manager.next_id_for_asset(),
            key.clone().into(),
            Some(key.clone()),
            envref.clone(),
        );
        // Remove first so the second insert represents a genuine replacement rather than a
        // rejected duplicate claim. This test concerns identity-safe removal, not insertion.
        manager.remove_key_asset(&key).await;
        assert!(manager.try_insert_key_asset(&key, second.clone()).await);

        assert!(
            !manager.remove_key_asset_if(&key, first.id()).await,
            "the stale id must not match"
        );
        assert_eq!(
            manager.lookup_key_asset(&key).map(|a| a.id()),
            Some(second.id()),
            "the replacement survives"
        );

        assert!(manager.remove_key_asset_if(&key, second.id()).await);
        assert!(manager.lookup_key_asset(&key).is_none());
    }

    /// `vts8.5` (unit half) — a data-format *refinement* is not a mismatch.
    ///
    /// `csv:comma` narrows `csv` without changing which parser reads it, so a filename extension
    /// of `csv` is consistent with it. The check compared whole strings before it was hoisted and
    /// warned on every legitimate refinement.
    #[test]
    fn data_format_base_strips_the_refinement() {
        assert_eq!(super::data_format_base("csv"), "csv");
        assert_eq!(super::data_format_base("csv:comma"), "csv");
        assert_eq!(super::data_format_base("csv:tab"), "csv");
        assert_eq!(super::data_format_base(""), "");
    }

    /// The soft tier is silent when everything agrees, and specific when it does not.
    #[test]
    fn soft_consistency_entries_report_only_real_divergence() {
        let quiet = super::soft_consistency_entries("csv", Some("csv"), "text/csv", "text/csv");
        assert!(
            quiet.is_empty(),
            "consistent metadata must not warn: {quiet:?}"
        );

        let refined =
            super::soft_consistency_entries("csv:comma", Some("csv"), "text/csv", "text/csv");
        assert!(
            refined.is_empty(),
            "a refinement is consistent with its base extension: {refined:?}"
        );

        let mismatched =
            super::soft_consistency_entries("csv", Some("json"), "text/csv", "text/csv");
        assert_eq!(mismatched.len(), 1);
        assert!(mismatched[0].message.contains("json"));

        let overridden =
            super::soft_consistency_entries("csv", Some("csv"), "text/plain", "text/csv");
        assert_eq!(overridden.len(), 1);
        assert!(overridden[0].message.contains("text/plain"));

        // An absent media type is not a divergence — it means "derive".
        let derived = super::soft_consistency_entries("csv", Some("csv"), "", "text/csv");
        assert!(derived.is_empty());
    }

    // ==================================================================================
    // Expiry provenance — `dependency-audit-and-expiry-provenance` Step 4 (Phase 3 U3).
    // ==================================================================================

    /// The log messages of `metadata`; empty for legacy metadata.
    fn expiry_test_log(metadata: &Metadata) -> Vec<String> {
        match metadata {
            Metadata::MetadataRecord(mr) => mr.log.iter().map(|e| e.message.clone()).collect(),
            Metadata::LegacyMetadata(_) => Vec::new(),
        }
    }

    /// A `SimpleEnvironment` over a fresh memory store.
    fn expiry_test_envref() -> EnvRef<SimpleEnvironment<Value>> {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.to_ref()
    }

    /// Write a stored `Ready` copy of `key`, as an earlier run would have left it.
    async fn store_ready_copy(
        envref: &EnvRef<SimpleEnvironment<Value>>,
        key: &Key,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut mr = MetadataRecord::new();
        mr.status = Status::Ready;
        mr.version = Some(Version::new(7));
        envref
            .get_async_store()
            .set(key, b"stored bytes", &Metadata::MetadataRecord(mr))
            .await?;
        Ok(())
    }

    /// A live keyed `Ready` asset whose value is also in the store, as `mark_expired_status`
    /// requires before it persists.
    async fn ready_keyed_asset(
        id: u64,
        key: &Key,
        envref: &EnvRef<SimpleEnvironment<Value>>,
    ) -> Result<AssetRef<SimpleEnvironment<Value>>, Box<dyn std::error::Error>> {
        store_ready_copy(envref, key).await?;
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            id,
            Query::from(key.clone()).into(),
            Some(key.clone()),
            envref.clone(),
        )
        .to_ref();
        {
            let mut lock = asset.data.write().await;
            lock.data = Some(Arc::new(Value::from("value")));
            lock.set_status(Status::Ready)?;
        }
        Ok(asset)
    }

    #[tokio::test]
    async fn mark_expired_status_persists_reason_with_status(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let key = parse_key("prov/m.txt")?;
        let asset = ready_keyed_asset(9901, &key, &envref).await?;
        let reason = ExpiryReason::Direct {
            cause: ExpiryCause::Explicit,
        };

        assert!(asset.mark_expired_status(reason.clone()).await?);

        let live = asset.get_metadata().await?;
        assert_eq!(live.status(), Status::Expired);
        assert_eq!(live.expiry_reason(), Some(reason.clone()));

        // The persisted copy carries the reason with the status: it was recorded before the
        // metadata was cloned for `set_metadata`.
        let stored = envref.get_async_store().get_metadata(&key).await?;
        assert_eq!(stored.status(), Status::Expired);
        assert_eq!(stored.expiry_reason(), Some(reason));
        assert!(expiry_test_log(&stored)
            .iter()
            .any(|m| m == "prov/m.txt expired: expiration was requested explicitly"));
        Ok(())
    }

    #[tokio::test]
    async fn mark_expired_status_calls_record_expiry_once_under_the_lock(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let key = parse_key("prov/once.txt")?;
        let asset = ready_keyed_asset(9902, &key, &envref).await?;

        // A reader racing the transition: it must never see `Expired` without its reason, which
        // is what "recorded under the same lock" means observably.
        let observer = asset.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_reader = stop.clone();
        let reader = tokio::spawn(async move {
            let mut torn = 0usize;
            while !stop_reader.load(Ordering::SeqCst) {
                {
                    let lock = observer.data.read().await;
                    if lock.status == Status::Expired && lock.metadata.expiry_reason().is_none() {
                        torn += 1;
                    }
                }
                tokio::task::yield_now().await;
            }
            torn
        });

        let first = ExpiryReason::Direct {
            cause: ExpiryCause::Explicit,
        };
        let second = ExpiryReason::Direct {
            cause: ExpiryCause::Removed,
        };
        assert!(asset.mark_expired_status(first.clone()).await?);
        // A second expiry of an already-`Expired` asset records nothing.
        assert!(!asset.mark_expired_status(second).await?);

        stop.store(true, Ordering::SeqCst);
        assert_eq!(reader.await?, 0, "a reader saw Expired without its reason");

        let metadata = asset.get_metadata().await?;
        assert_eq!(metadata.expiry_reason(), Some(first));
        let expiry_lines = expiry_test_log(&metadata)
            .into_iter()
            .filter(|m| m.starts_with("prov/once.txt expired:"))
            .count();
        assert_eq!(expiry_lines, 1, "record_expiry must run once, on the transition only");
        Ok(())
    }

    #[tokio::test]
    async fn expire_stored_copy_calls_record_expiry() -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let key = parse_key("prov/stored.txt")?;
        store_ready_copy(&envref, &key).await?;
        let reason = ExpiryReason::Cascaded {
            cause: ExpiryCause::Updated {
                version: Version::new(42),
            },
            root: DependencyKey::new("-R/prov/a.csv"),
            via: DependencyKey::new("-R/prov/b.csv"),
        };

        let manager = envref.get_asset_manager();
        expire_stored_copy(&*manager, envref.get_async_store(), &key, &reason).await;

        let stored = envref.get_async_store().get_metadata(&key).await?;
        assert_eq!(stored.status(), Status::Expired);
        assert_eq!(stored.expiry_reason(), Some(reason));
        assert!(expiry_test_log(&stored).iter().any(|m| m
            == "prov/stored.txt expired: new content of -R/prov/a.csv triggered a cascade \
                expiration via direct dependency -R/prov/b.csv"));
        Ok(())
    }

    /// AC-5 of `cancel-superseded-evaluations`: one detached run per key; `remove_if` ignores
    /// another asset, `take` empties the slot.
    #[tokio::test]
    async fn detached_runs_hold_one_run_per_key() -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let key = parse_key("detached/out.txt")?;
        let run = |id: u64| {
            AssetData::<SimpleEnvironment<Value>>::new(
                id,
                key.clone().into(),
                Some(key.clone()),
                envref.clone(),
            )
            .to_ref()
        };
        let (first, second) = (run(9801), run(9802));
        let runs = DetachedRuns::new();
        assert!(!runs.has(&key));
        assert!(runs.try_insert(&key, first.clone()));
        assert!(!runs.try_insert(&key, second.clone()), "a second detached run is refused");
        assert!(!runs.remove_if(&key, second.id()), "another asset's id removes nothing");
        assert!(runs.has(&key));
        assert_eq!(runs.all().len(), 1);
        assert_eq!(runs.take(&key).map(|r| r.id()), Some(first.id()));
        assert!(runs.take(&key).is_none());
        assert!(runs.try_insert(&key, second.clone()));
        assert!(runs.remove_if(&key, second.id()));
        assert!(!runs.has(&key));
        Ok(())
    }

    #[tokio::test]
    async fn expire_dependencies_result_assigns_cascaded_reason_per_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let a = parse_key("prov/a.csv")?;
        let b = parse_key("prov/b.csv")?;
        let c = parse_key("prov/c.txt")?;
        for key in [&a, &b, &c] {
            store_ready_copy(&envref, key).await?;
        }
        // An untracked (query) asset found in b's dependent list.
        let query_asset = AssetData::<SimpleEnvironment<Value>>::new(
            9903,
            parse_query("prov/b.csv/-/q")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        {
            let mut lock = query_asset.data.write().await;
            lock.data = Some(Arc::new(Value::from("q")));
            lock.set_status(Status::Ready)?;
        }

        let (ka, kb, kc) = (
            DependencyKey::from(&a),
            DependencyKey::from(&b),
            DependencyKey::from(&c),
        );
        // `DependencyManager::expire` reports the root itself (via == root), then the walk.
        let expired = crate::dependencies::ExpiredDependents {
            root: Some(ka.clone()),
            keys: vec![
                crate::dependencies::ExpiredKey {
                    key: ka.clone(),
                    via: ka.clone(),
                },
                crate::dependencies::ExpiredKey {
                    key: kb.clone(),
                    via: ka.clone(),
                },
                crate::dependencies::ExpiredKey {
                    key: kc.clone(),
                    via: kb.clone(),
                },
            ],
            assets: vec![(query_asset.downgrade(), kb.clone())],
        };
        let manager = envref.get_asset_manager();
        manager
            .expire_dependencies_result(expired, ExpiryCause::Explicit)
            .await;

        let store = envref.get_async_store();
        assert_eq!(
            store.get_metadata(&a).await?.expiry_reason(),
            Some(ExpiryReason::Direct {
                cause: ExpiryCause::Explicit
            }),
            "the root is not cascaded from itself"
        );
        assert_eq!(
            store.get_metadata(&b).await?.expiry_reason(),
            Some(ExpiryReason::Cascaded {
                cause: ExpiryCause::Explicit,
                root: ka.clone(),
                via: ka.clone(),
            })
        );
        assert_eq!(
            store.get_metadata(&c).await?.expiry_reason(),
            Some(ExpiryReason::Cascaded {
                cause: ExpiryCause::Explicit,
                root: ka.clone(),
                via: kb.clone(),
            })
        );
        assert_eq!(
            query_asset.get_metadata().await?.expiry_reason(),
            Some(ExpiryReason::Cascaded {
                cause: ExpiryCause::Explicit,
                root: ka,
                via: kb,
            })
        );
        Ok(())
    }

    /// A pure query asset's expiry cascades to dependents that recorded an edge on its query.
    #[tokio::test]
    async fn query_asset_expiry_cascades_by_query_identity(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let query = parse_query("make_q")?;
        let b = parse_key("prov/from_query.txt")?;
        store_ready_copy(&envref, &b).await?;
        let (kq, kb) = (DependencyKey::from(&query), DependencyKey::from(&b));
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();
        let _ = dm.register_version(&kq, Version::new(1)).await;
        let _ = dm.add_dependency(&kb, &kq, Version::new(1)).await?;

        let query_asset = AssetData::<SimpleEnvironment<Value>>::new(
            manager.next_id_for_asset(),
            query.clone().into(),
            None,
            envref.clone(),
        )
        .to_ref();
        {
            let mut lock = query_asset.data.write().await;
            lock.data = Some(Arc::new(Value::from("q")));
            lock.set_status(Status::Ready)?;
        }
        query_asset
            .expire_with_reason(ExpiryReason::Direct {
                cause: ExpiryCause::Explicit,
            })
            .await?;

        let stored = envref.get_async_store().get_metadata(&b).await?;
        assert_eq!(stored.status(), Status::Expired);
        assert_eq!(
            stored.expiry_reason(),
            Some(ExpiryReason::Cascaded {
                cause: ExpiryCause::Explicit,
                root: kq.clone(),
                via: kq,
            })
        );
        Ok(())
    }

    /// `reset` clears the per-run progress flag, so a reused asset's in-run progress is applied.
    #[tokio::test]
    async fn reset_clears_progress_finalized() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let mut d = AssetData::<SimpleEnvironment<Value>>::new(
            40,
            parse_query("reset_me").unwrap().into(),
            None,
            envref.clone(),
        );
        d.progress_finalized = true;
        d.reset();
        assert!(!d.progress_finalized);
    }

    #[tokio::test]
    async fn cascade_expire_dependents_takes_the_cause() -> Result<(), Box<dyn std::error::Error>>
    {
        let envref = expiry_test_envref();
        let a = parse_key("prov/src.csv")?;
        let b = parse_key("prov/dep.txt")?;
        store_ready_copy(&envref, &b).await?;
        let (ka, kb) = (DependencyKey::from(&a), DependencyKey::from(&b));
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();
        let _ = dm.register_version(&ka, Version::new(1)).await;
        let _ = dm.add_dependency(&kb, &ka, Version::new(1)).await?;

        manager
            .cascade_expire_dependents(&ka, ExpiryCause::Removed)
            .await;

        let stored = envref.get_async_store().get_metadata(&b).await?;
        assert_eq!(stored.status(), Status::Expired);
        assert_eq!(
            stored.expiry_reason(),
            Some(ExpiryReason::Cascaded {
                cause: ExpiryCause::Removed,
                root: ka.clone(),
                via: ka,
            })
        );
        assert!(expiry_test_log(&stored).iter().any(|m| m
            == "prov/dep.txt expired: the removal of -R/prov/src.csv triggered a cascade \
                expiration"));
        Ok(())
    }

    #[tokio::test]
    async fn stale_dependency_records_dependency_key_not_id(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let dep_key = parse_key("prov/input.csv")?;
        let dependency = AssetData::<SimpleEnvironment<Value>>::new(
            987_654_321,
            Query::from(dep_key.clone()).into(),
            Some(dep_key.clone()),
            envref.clone(),
        )
        .to_ref();
        let other = AssetData::<SimpleEnvironment<Value>>::new(
            987_654_322,
            parse_query("prov/other.csv/-/q")?.into(),
            None,
            envref.clone(),
        )
        .to_ref();
        let asset = AssetData::<SimpleEnvironment<Value>>::new(
            123_456_789,
            parse_query("prov/out.txt")?.into(),
            Some(parse_key("prov/out.txt")?),
            envref.clone(),
        )
        .to_ref();

        asset.note_expired_dependency(&dependency).await?;
        // A second stale dependency adds a log line but does not replace the first.
        asset.note_expired_dependency(&other).await?;

        let lock = asset.data.read().await;
        assert_eq!(
            lock.stale_dependency,
            Some(DependencyKey::from(&dep_key)),
            "the first stale dependency wins, recorded by key"
        );
        let log = expiry_test_log(&lock.metadata);
        assert!(log
            .iter()
            .any(|m| m.contains("Dependency -R/prov/input.csv of prov/out.txt expired")));
        assert!(log.iter().any(|m| m.contains("prov/other.csv/-/q")));
        for message in &log {
            for id in ["987654321", "987654322", "123456789"] {
                assert!(
                    !message.contains(id),
                    "log line names a runtime asset id: {}",
                    message
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn explicit_expire_of_stored_copy_records_reason(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let key = parse_key("prov/only_stored.txt")?;
        store_ready_copy(&envref, &key).await?;

        envref.get_asset_manager().expire(&key).await?;

        let stored = envref.get_async_store().get_metadata(&key).await?;
        assert_eq!(stored.status(), Status::Expired);
        assert_eq!(
            stored.expiry_reason(),
            Some(ExpiryReason::Direct {
                cause: ExpiryCause::Explicit
            })
        );
        assert!(expiry_test_log(&stored)
            .iter()
            .any(|m| m == "prov/only_stored.txt expired: expiration was requested explicitly"));
        Ok(())
    }

    // ---- OnLoad dependency check in try_fast_track (design Step 7) -----------------------------

    /// Delegates to a memory store; `data/a.txt` reads fail while `failing` is set.
    struct DependencyFailingStore {
        inner: AsyncMemoryStore,
        failing: bool,
    }

    #[async_trait]
    impl AsyncStore for DependencyFailingStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            self.inner.get(key).await
        }

        async fn set_metadata(&self, key: &Key, metadata: &Metadata) -> Result<(), Error> {
            self.inner.set_metadata(key, metadata).await
        }

        async fn get_metadata(&self, key: &Key) -> Result<Metadata, Error> {
            if self.failing && key.encode() == "data/a.txt" {
                return Err(Error::key_read_error(key, "DependencyFailingStore", "intentional failure"));
            }
            self.inner.get_metadata(key).await
        }

        async fn set(&self, key: &Key, data: &[u8], metadata: &Metadata) -> Result<(), Error> {
            self.inner.set(key, data, metadata).await
        }

        async fn contains(&self, key: &Key) -> Result<bool, Error> {
            if self.failing && key.encode() == "data/a.txt" {
                return Err(Error::key_read_error(key, "DependencyFailingStore", "intentional failure"));
            }
            self.inner.contains(key).await
        }

        async fn remove(&self, key: &Key) -> Result<(), Error> {
            self.inner.remove(key).await
        }
    }

    type OnLoadEnv = crate::context::GenericEnvironment<Value, (), crate::environment_builder::Inline>;

    /// `data/b.txt` is stored `Ready` and records `-R/data/a.txt` at `recorded`. `data/a.txt` is
    /// stored `Source` with `current` as its version (`None`: absent from the store). The
    /// environment is fresh, so its dependency manager knows no version. Returns whether
    /// `b.txt` was fast-tracked.
    async fn fast_track_b(
        policy: crate::environment_builder::DependencyAuditPolicy,
        recorded: Version,
        current: Option<Version>,
        failing: bool,
    ) -> bool {
        let a = parse_key("data/a.txt").unwrap();
        let b = parse_key("data/b.txt").unwrap();
        let inner = AsyncMemoryStore::new(&Key::new());
        if let Some(version) = current {
            let mut record = MetadataRecord::new();
            record.with_key(a.clone());
            record.with_type_identifier("Text".to_owned());
            record.with_status(Status::Source);
            record.version = Some(version);
            inner.set(&a, b"hello", &Metadata::MetadataRecord(record)).await.unwrap();
        }
        let mut record = MetadataRecord::new();
        record.with_key(b.clone());
        record.with_type_identifier("Text".to_owned());
        record.data_format = Some("txt".to_owned());
        record.with_status(Status::Ready);
        record.add_dependency(DependencyRecord::new(
            crate::metadata::DependencyKey::from(&a),
            recorded,
        ));
        inner.set(&b, b"HELLO", &Metadata::MetadataRecord(record)).await.unwrap();

        let envref = crate::environment_builder::EnvironmentBuilder::<
            Value,
            (),
            crate::environment_builder::Inline,
        >::new()
        .with_async_store(Arc::new(DependencyFailingStore { inner, failing }))
        .with_asset_manager_options(
            crate::environment_builder::AssetManagerOptions::default().with_dependency_audit(policy),
        )
        .build()
        .unwrap();
        let mut asset =
            AssetData::<OnLoadEnv>::new(7001, b.clone().into(), Some(b.clone()), envref.clone());
        asset.try_fast_track().await.unwrap()
    }

    #[tokio::test]
    async fn on_load_refuses_fast_track_on_mismatch() {
        use crate::environment_builder::DependencyAuditPolicy::OnLoad;
        let served = fast_track_b(OnLoad, Version::new(1), Some(Version::new(2)), false).await;
        assert!(!served, "a moved dependency version refuses the fast track");
        let served = fast_track_b(OnLoad, Version::new(1), Some(Version::new(1)), false).await;
        assert!(served, "an unchanged dependency version is served");
    }

    #[tokio::test]
    async fn on_load_refuses_fast_track_on_missing_version() {
        use crate::environment_builder::DependencyAuditPolicy::OnLoad;
        // Current 0 against a concrete recorded version must refuse (not `Version::matches`).
        let served = fast_track_b(OnLoad, Version::new(1), Some(Version::unknown()), false).await;
        assert!(!served, "stored with no version");
        let served = fast_track_b(OnLoad, Version::new(1), None, false).await;
        assert!(!served, "dependency absent from the store");
    }

    #[tokio::test]
    async fn on_load_refuses_fast_track_on_store_error() {
        use crate::environment_builder::DependencyAuditPolicy::OnLoad;
        let served = fast_track_b(OnLoad, Version::new(1), Some(Version::new(1)), true).await;
        assert!(!served, "a store that cannot answer refuses");
    }

    #[tokio::test]
    async fn on_load_does_not_refuse_recorded_unknown_version() {
        use crate::environment_builder::DependencyAuditPolicy::OnLoad;
        let served = fast_track_b(OnLoad, Version::unknown(), Some(Version::new(2)), false).await;
        assert!(served, "a recorded unknown is compatible with any current version");
        let served = fast_track_b(OnLoad, Version::unknown(), Some(Version::unknown()), false).await;
        assert!(served);
    }

    #[tokio::test]
    async fn explicit_ignores_unknown_map_entries() {
        use crate::environment_builder::DependencyAuditPolicy::Explicit;
        let served = fast_track_b(Explicit, Version::new(1), Some(Version::new(2)), false).await;
        assert!(served, "under Explicit the load does not resolve dependency versions");
        let served = fast_track_b(Explicit, Version::new(1), None, true).await;
        assert!(served, "nor does it ask the store");
    }

    // --- Step 8: folder-listing dependencies ---

    #[tokio::test]
    async fn register_plan_dependencies_adds_unknown_edge_for_unregistered_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let dependent = parse_key("data/index.txt")?;
        let dir = DependencyKey::from_dir_key(&parse_key("data")?);
        assert_eq!(
            manager.dependency_manager().get_version(&dir).await,
            None,
            "precondition: nothing registered a version for the listing"
        );

        manager
            .register_plan_dependencies(
                &dependent,
                &[crate::dependencies::PlanDependency::new(
                    dir.clone(),
                    crate::dependencies::DependencyRelation::StateArgument,
                )],
            )
            .await?;

        // The edge exists and records `unknown`: a concrete current version contradicts it.
        let findings = manager
            .dependency_manager()
            .stale_edges(&dir, Version::new(5))
            .await;
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].dependent, DependencyKey::from(&dependent));
        assert!(findings[0].expected.is_unknown());
        Ok(())
    }

    #[tokio::test]
    async fn dependency_blocks_fast_track_is_false_for_listing_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let key = parse_key("data/index.txt")?;
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(9801, key.clone().into(), Some(key), envref.clone());
        let dir = DependencyKey::from_dir_key(&parse_key("data")?);
        assert!(!asset.dependency_blocks_fast_track(&manager, &dir).await);
        Ok(())
    }

    /// AC-7 of `js-store-page-metadata-status`: a stored dependency with no status is
    /// inconclusive, as an unreadable one is, and does not refuse its dependent's fast track.
    #[tokio::test]
    async fn dependency_blocks_fast_track_is_false_for_status_none(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let manager = envref.get_asset_manager();
        let dep = parse_key("data/dep.txt")?;
        envref
            .get_async_store()
            .set(&dep, b"dep", &Metadata::MetadataRecord(MetadataRecord::new()))
            .await?;
        assert_eq!(envref.get_async_store().get_metadata(&dep).await?.status(), Status::None);
        let key = parse_key("data/index.txt")?;
        let asset =
            AssetData::<SimpleEnvironment<Value>>::new(9802, key.clone().into(), Some(key), envref.clone());
        assert!(!asset.dependency_blocks_fast_track(&manager, &DependencyKey::from(&dep)).await);
        Ok(())
    }

    /// AC-3 and AC-6 of `js-store-page-metadata-status`: only `None` without a recorded version
    /// is mapped; every declared status is kept.
    #[test]
    fn reusable_stored_status_maps_only_none_without_version() {
        let zero = Version::unknown();
        assert_eq!(reusable_stored_status(Status::None, zero, false), Status::Source);
        assert_eq!(reusable_stored_status(Status::None, zero, true), Status::Ready);
        let known = Version::from_content(b"x");
        assert_eq!(reusable_stored_status(Status::None, known, false), Status::None);
        for status in [
            Status::Source,
            Status::Ready,
            Status::Override,
            Status::Error,
            Status::Expired,
            Status::Volatile,
        ] {
            for has_recipe in [false, true] {
                assert_eq!(reusable_stored_status(status, zero, has_recipe), status);
            }
        }
    }

    // --- Step 9: content changed outside Liquers (Part G) ---

    #[test]
    fn external_change_action_decision_table() {
        let (v, ui, co) = (
            Version::from_content(b"x"),
            ExternalChangePolicy::UserInput,
            ExternalChangePolicy::Corrupted,
        );
        let input = Some(ExternalChangeAction::AcceptAsInput { actual: v });
        for policy in [ui, co] {
            assert_eq!(external_change_action(Status::Source, false, policy, v), input);
            // A recipe added since: a Source is still input.
            assert_eq!(external_change_action(Status::Source, true, policy, v), input);
            assert_eq!(external_change_action(Status::Override, false, policy, v), input);
            assert_eq!(external_change_action(Status::Override, true, policy, v), input);
            // The recipe removed since: nothing to recompute from.
            assert_eq!(external_change_action(Status::Ready, false, policy, v), input);
            assert_eq!(external_change_action(Status::Expired, false, policy, v), input);
        }
        for status in [Status::Ready, Status::Expired] {
            assert_eq!(
                external_change_action(status, true, ui, v),
                Some(ExternalChangeAction::ConvertToOverride { actual: v })
            );
            assert_eq!(
                external_change_action(status, true, co, v),
                Some(ExternalChangeAction::Delete)
            );
        }
        // No metadata at all: recorded version 0 on a stored Source or None.
        let zero = Version::unknown();
        for stored in [Status::Source, Status::None] {
            assert_eq!(external_change_status(stored, zero, false), Status::Source);
            assert_eq!(external_change_status(stored, zero, true), Status::Ready);
            let without = external_change_status(stored, zero, false);
            let with = external_change_status(stored, zero, true);
            for policy in [ui, co] {
                assert_eq!(external_change_action(without, false, policy, v), input);
            }
            assert_eq!(
                external_change_action(with, true, ui, v),
                Some(ExternalChangeAction::ConvertToOverride { actual: v })
            );
            assert_eq!(external_change_action(with, true, co, v), Some(ExternalChangeAction::Delete));
        }
        // A recorded version, or any other stored status, is taken as it is.
        let recorded = Version::from_content(b"old");
        assert_eq!(external_change_status(Status::Source, recorded, true), Status::Source);
        assert_eq!(external_change_status(Status::None, recorded, true), Status::None);
        assert_eq!(external_change_status(Status::Ready, zero, true), Status::Ready);
        assert_eq!(external_change_status(Status::Override, zero, true), Status::Override);
    }

    #[test]
    fn external_change_action_statuses_not_checked() {
        let v = Version::from_content(b"x");
        let unchecked = [
            Status::None,
            Status::Directory,
            Status::Recipe,
            Status::Submitted,
            Status::Dependencies,
            Status::Processing,
            Status::Partial,
            Status::Error,
            Status::Storing,
            Status::Cancelled,
            Status::Volatile,
        ];
        for policy in [ExternalChangePolicy::UserInput, ExternalChangePolicy::Corrupted] {
            for has_recipe in [false, true] {
                for status in unchecked {
                    assert_eq!(
                        external_change_action(status, has_recipe, policy, v),
                        None,
                        "{status:?} has no reusable stored value to protect"
                    );
                }
            }
        }
        // With a recorded version, a stored `None` is not the "no metadata" case: not checked.
        assert!(!external_change_checked(Status::None, Version::new(5)));
        assert!(external_change_checked(Status::None, Version::unknown()));
        for status in unchecked {
            if status != Status::None {
                assert!(!external_change_checked(status, Version::unknown()), "{status:?}");
            }
        }
    }

    #[test]
    fn source_is_always_input_under_both_policies() {
        let v = Version::from_content(b"edited");
        for policy in [ExternalChangePolicy::UserInput, ExternalChangePolicy::Corrupted] {
            for has_recipe in [false, true] {
                let action = external_change_action(Status::Source, has_recipe, policy, v);
                match action {
                    Some(ExternalChangeAction::AcceptAsInput { actual }) => assert_eq!(actual, v),
                    Some(ExternalChangeAction::ConvertToOverride { .. }) => {
                        panic!("Source is never converted")
                    }
                    Some(ExternalChangeAction::Delete) => panic!("Source is never deleted"),
                    None => panic!("Source is always checked"),
                }
            }
        }
    }

    /// `route/a.txt` and `route/b.txt` stored `Ready` at version 7; unless `edge_only`, `a`'s
    /// version is registered and `b` depends on it at 7. With `edge_only`, `b` depends on `a` at
    /// 1 and `a` has no registered version (an audit gap).
    async fn route_fixture(
        edge_only: bool,
    ) -> Result<(EnvRef<SimpleEnvironment<Value>>, Key, Key), Box<dyn std::error::Error>> {
        let envref = expiry_test_envref();
        let a = parse_key("route/a.txt")?;
        let b = parse_key("route/b.txt")?;
        store_ready_copy(&envref, &a).await?;
        store_ready_copy(&envref, &b).await?;
        let manager = envref.get_asset_manager();
        let dm = manager.dependency_manager();
        let (ka, kb) = (DependencyKey::from(&a), DependencyKey::from(&b));
        if edge_only {
            let _ = dm.add_dependency(&kb, &ka, Version::new(1)).await?;
        } else {
            let _ = dm.register_version(&ka, Version::new(7)).await;
            let _ = dm.add_dependency(&kb, &ka, Version::new(7)).await?;
        }
        Ok((envref, a, b))
    }

    async fn stored_reason(
        envref: &EnvRef<SimpleEnvironment<Value>>,
        key: &Key,
    ) -> Result<Option<ExpiryReason>, Box<dyn std::error::Error>> {
        Ok(envref.get_async_store().get_metadata(key).await?.expiry_reason())
    }

    /// Every route into `Expired` sets its reason: `Direct` on the asset whose cause it is (only
    /// deadline, explicit and stale dependency), `Cascaded { cause, root, via }` on its
    /// dependents (Phase 3 route table).
    #[tokio::test]
    async fn each_route_sets_its_reason() -> Result<(), Box<dyn std::error::Error>> {
        let cascaded = |cause: ExpiryCause, root: &Key| ExpiryReason::Cascaded {
            cause,
            root: DependencyKey::from(root),
            via: DependencyKey::from(root),
        };

        // Deadline: the queued monitor's call.
        {
            let (envref, a, b) = route_fixture(false).await?;
            let asset = ready_keyed_asset(9951, &a, &envref).await?;
            let expiration_time = ExpirationTime::At(chrono::Utc::now());
            let cause = ExpiryCause::Deadline { expiration_time };
            asset
                .expire_with_reason(ExpiryReason::Direct { cause: cause.clone() })
                .await?;
            assert_eq!(
                asset.get_metadata().await?.expiry_reason(),
                Some(ExpiryReason::Direct { cause: cause.clone() })
            );
            assert_eq!(stored_reason(&envref, &b).await?, Some(cascaded(cause, &a)));
        }
        // Explicit: `AssetManager::expire` of a stored copy.
        {
            let (envref, a, b) = route_fixture(false).await?;
            envref.get_asset_manager().expire(&a).await?;
            assert_eq!(
                stored_reason(&envref, &a).await?,
                Some(ExpiryReason::Direct { cause: ExpiryCause::Explicit })
            );
            assert_eq!(stored_reason(&envref, &b).await?, Some(cascaded(ExpiryCause::Explicit, &a)));
        }
        // Audit: the audited key is not expired.
        {
            let (envref, a, b) = route_fixture(true).await?;
            envref
                .get_asset_manager()
                .trigger_dependency_audit_all_registered()
                .await?;
            assert_eq!(stored_reason(&envref, &a).await?, None);
            assert_eq!(
                stored_reason(&envref, &b).await?,
                Some(cascaded(ExpiryCause::Audit { found: Version::new(7) }, &a))
            );
        }
        // Stale dependency: noted during the run, decided at finalization.
        {
            let (envref, a, _b) = route_fixture(false).await?;
            let dependency = AssetData::<SimpleEnvironment<Value>>::new(
                9952,
                Query::from(a.clone()).into(),
                Some(a.clone()),
                envref.clone(),
            )
            .to_ref();
            let consumer = AssetData::<SimpleEnvironment<Value>>::new(
                9953,
                parse_query("route/c.txt")?.into(),
                None,
                envref.clone(),
            )
            .to_ref();
            consumer.data.write().await.data = Some(Arc::new(Value::from("value")));
            consumer.note_expired_dependency(&dependency).await?;
            consumer.finalize_status_with_version(None).await;
            assert_eq!(consumer.status().await, Status::Expired);
            assert_eq!(
                consumer.get_metadata().await?.expiry_reason(),
                Some(ExpiryReason::Direct {
                    cause: ExpiryCause::StaleDependency {
                        dependency: DependencyKey::from(&a)
                    }
                })
            );
        }
        // Updated: new content through Liquers.
        {
            let (envref, a, b) = route_fixture(false).await?;
            let mut record = MetadataRecord::new();
            record.type_identifier = "Text".to_string();
            record.type_name = "text".to_string();
            record.data_format = Some("txt".to_string());
            envref.get_asset_manager().set_binary(&a, b"new", record).await?;
            assert_eq!(stored_reason(&envref, &a).await?, None);
            assert_eq!(
                stored_reason(&envref, &b).await?,
                Some(cascaded(
                    ExpiryCause::Updated { version: Version::from_content(b"new") },
                    &a
                ))
            );
        }
        // Removed: the key is gone.
        {
            let (envref, a, b) = route_fixture(false).await?;
            envref.get_asset_manager().remove(&a).await?;
            assert!(!envref.get_async_store().contains(&a).await?);
            assert_eq!(stored_reason(&envref, &b).await?, Some(cascaded(ExpiryCause::Removed, &a)));
        }
        // Updated in store: content changed outside Liquers; the root becomes input.
        {
            let (envref, a, b) = route_fixture(false).await?;
            let actual = Version::from_content(b"stored bytes");
            let recorded = envref.get_async_store().get_metadata(&a).await?;
            envref
                .get_asset_manager()
                .apply_external_change(
                    &a,
                    &recorded,
                    actual,
                    ExternalChangeAction::AcceptAsInput { actual },
                )
                .await?;
            let a_meta = envref.get_async_store().get_metadata(&a).await?;
            assert_eq!(a_meta.expiry_reason(), None);
            assert_eq!(a_meta.version(), Some(actual));
            assert_eq!(
                stored_reason(&envref, &b).await?,
                Some(cascaded(ExpiryCause::UpdatedInStore { actual }, &a))
            );
        }
        Ok(())
    }

    // --- recipe-provider listing contract: deep listing, can_make, removedir ---

    async fn listing_fixture_store() -> AsyncMemoryStore {
        let store = AsyncMemoryStore::new(&Key::new());
        let files: [(&str, &[u8]); 5] = [
            ("data/a.txt", b"a"),
            ("data/sub/b.txt", b"b"),
            ("recipes.yaml", b"recipes:\n  - query: mk/root.txt\n"),
            ("data/recipes.yaml", b"recipes:\n  - query: mk/top.txt\n"),
            ("data/sub/recipes.yaml", b"recipes:\n  - query: mk/deep.txt\n"),
        ];
        for (k, v) in files {
            store
                .set(&parse_key(k).expect("key"), v, &Metadata::new())
                .await
                .expect("set");
        }
        store
    }

    async fn deep_listing_checks<E: Environment<Value = Value>>(envref: EnvRef<E>) {
        let manager = envref.get_asset_manager();
        let data = parse_key("data").expect("key");
        let deep = manager.listdir_keys_deep(&data).await.expect("deep");
        for d in ["data", "data/sub"] {
            let d = parse_key(d).expect("key");
            for k in manager.listdir_keys(&d).await.expect("shallow") {
                assert!(deep.contains(&k), "{k} missing from deep listing");
            }
        }
        assert!(!deep.contains(&data));
        assert!(deep.iter().all(|k| k.has_key_prefix(&data)));
        let mut sorted = deep.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(deep, sorted);
        for name in ["data/top.txt", "data/sub/deep.txt"] {
            assert!(deep.contains(&parse_key(name).expect("key")));
        }
        // C3
        let all = manager.keys().await.expect("keys");
        assert!(all.contains(&parse_key("root.txt").expect("key")));
        // C4
        for k in &all {
            assert!(manager.contains(k).await.expect("contains"), "{k}");
        }
    }

    #[tokio::test]
    async fn listdir_keys_deep_is_complete_default_manager() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(listing_fixture_store().await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        deep_listing_checks(env.to_ref()).await;
    }

    #[tokio::test]
    async fn listdir_keys_deep_is_complete_immediate_manager() {
        let mut env: ImmediateEnvironment<Value> = ImmediateEnvironment::new();
        env.with_async_store(Box::new(listing_fixture_store().await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        deep_listing_checks(env.to_ref()).await;
    }

    #[tokio::test]
    async fn removedir_unmaps_a_live_asset_of_the_directorys_own_recipe() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(listing_fixture_store().await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        env.command_registry
            .register_command(CommandKey::new_name("mk"), |_, _, _| Ok(Value::from("x")))
            .expect("register mk");
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();
        let top = parse_key("data/top.txt").expect("key");
        manager.get(&top).await.expect("get").get().await.expect("value");
        assert!(manager.lookup_key_asset(&top).is_some());
        manager.removedir(&parse_key("data").expect("key")).await.expect("removedir");
        assert!(manager.lookup_key_asset(&top).is_none());
    }

    #[tokio::test]
    async fn manager_can_make_covers_unlisted_producible_keys() {
        struct Gen;
        #[async_trait]
        impl AsyncRecipeProvider<SimpleEnvironment<Value>> for Gen {
            async fn has_recipes(&self, _k: &Key, _e: EnvRef<SimpleEnvironment<Value>>) -> Result<bool, Error> {
                Ok(false)
            }
            async fn assets_with_recipes(
                &self,
                _k: &Key,
                _e: EnvRef<SimpleEnvironment<Value>>,
            ) -> Result<Vec<crate::query::ResourceName>, Error> {
                Ok(vec![])
            }
            async fn recipe_plan(&self, k: &Key, _e: EnvRef<SimpleEnvironment<Value>>) -> Result<crate::plan::Plan, Error> {
                Err(Error::key_not_found(k))
            }
            async fn recipe(&self, k: &Key, e: EnvRef<SimpleEnvironment<Value>>) -> Result<Recipe, Error> {
                self.recipe_opt(k, e).await?.ok_or_else(|| Error::key_not_found(k))
            }
            async fn recipe_opt(&self, k: &Key, _e: EnvRef<SimpleEnvironment<Value>>) -> Result<Option<Recipe>, Error> {
                Ok(k.filename()
                    .filter(|n| n.name.ends_with(".gen"))
                    .map(|_| Recipe::default()))
            }
        }
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.with_recipe_provider(Box::new(Gen));
        let envref = env.to_ref();
        let manager = envref.get_asset_manager();
        let key = parse_key("a/x.gen").expect("key");
        assert!(!manager.contains(&key).await.expect("contains"));
        assert!(manager.can_make(&key).await.expect("can_make"));
        assert!(!manager.can_make(&parse_key("a/x.txt").expect("key")).await.expect("can_make"));
        assert!(manager.get_asset_info(&key).await.is_ok());
    }

    /// The evaluation session (`crate::evaluation_session`) is held only by running contexts: once
    /// the last run in it ends, nothing keeps it alive, so the asset's weak reference is dead.
    #[tokio::test]
    async fn evaluation_session_ends_with_its_last_run() {
        let mut env = SimpleEnvironment::<Value>::new();
        env.command_registry
            .register_command(CommandKey::new_name("hello"), |_state, _args, _ctx| {
                Ok(Value::from("hi"))
            })
            .expect("register hello");
        let envref = env.to_ref();
        let asset = envref
            .get_asset_manager()
            .get_asset(&parse_query("hello").expect("query"))
            .await
            .expect("asset");
        asset.get().await.expect("state");
        // The run may still be finishing after the value is visible.
        for _ in 0..200 {
            if asset.evaluation_session().await.is_none() {
                return;
            }
            sleep(Duration::from_millis(5)).await;
        }
        panic!("the evaluation session outlived its last run");
    }

    // ==================================================================================
    // A parked inline caller takes over a dropped run — `design/inline-waiter-recovers-dropped-run/`
    // ==================================================================================

    /// How the first (gated) call of the `slow` command ends once its gate opens.
    #[derive(Clone, Copy)]
    enum SlowFirst {
        Ok,
        Err,
    }

    /// Shared state of the `slow` command: the first call parks on `release` and then ends as
    /// `first` says; every later call returns `"y"` at once.
    struct SlowGate {
        entered: AtomicUsize,
        release: tokio::sync::Notify,
        first: SlowFirst,
        asset: StdMutex<Option<AssetRef<ImmediateEnvironment<Value>>>>,
    }

    impl SlowGate {
        fn new(first: SlowFirst) -> Arc<Self> {
            Arc::new(SlowGate {
                entered: AtomicUsize::new(0),
                release: tokio::sync::Notify::new(),
                first,
                asset: StdMutex::new(None),
            })
        }

        fn entered(&self) -> usize {
            self.entered.load(Ordering::SeqCst)
        }

        /// The asset the command runs for, recorded by its first call.
        fn asset(&self) -> AssetRef<ImmediateEnvironment<Value>> {
            self.asset
                .lock()
                .expect("slot")
                .clone()
                .expect("the slow command has started")
        }
    }

    fn slow_env(gate: Arc<SlowGate>) -> EnvRef<ImmediateEnvironment<Value>> {
        let mut env = ImmediateEnvironment::<Value>::new();
        env.command_registry
            .register_async_command(CommandKey::new_name("slow"), move |_state, _args, context| {
                let gate = gate.clone();
                Box::pin(async move {
                    let call = gate.entered.fetch_add(1, Ordering::SeqCst);
                    if call > 0 {
                        return Ok(Value::from("y"));
                    }
                    *gate.asset.lock().expect("slot") = Some(context.get_asset_ref());
                    gate.release.notified().await;
                    match gate.first {
                        SlowFirst::Ok => Ok(Value::from("x")),
                        SlowFirst::Err => Err(Error::general_error("slow failed".to_string())),
                    }
                })
            })
            .expect("register slow");
        env.to_ref()
    }

    const WAITER_TIMEOUT: Duration = Duration::from_secs(2);

    /// AC-1: B is parked on A's run, A's future is dropped, B claims the asset and runs it.
    #[tokio::test]
    async fn inline_waiter_takes_over_dropped_run() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        drop(a);
        let asset = tokio::time::timeout(WAITER_TIMEOUT, b)
            .await
            .expect("the parked caller must take over the dropped run")?;
        assert_eq!(asset.get().await?.try_into_string()?, "y");
        assert_eq!(asset.status().await, Status::Ready);
        assert_eq!(gate.entered(), 2);
        Ok(())
    }

    /// AC-3: A's run ends `Ready`, `Error` or `Cancelled`; B returns without running the command
    /// and the asset keeps A's terminal status.
    async fn waiter_returns_when_runner_finishes(first: SlowFirst, cancel: bool, expected: Status) {
        let gate = SlowGate::new(first);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow").expect("query");
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        let finish = async {
            if cancel {
                // `cancel` waits for the run to settle, so A must be polled alongside it.
                let _ = asset.cancel().await;
            } else {
                gate.release.notify_one();
            }
        };
        let ((), ra, rb) =
            tokio::time::timeout(WAITER_TIMEOUT, async { futures::join!(finish, a, b) })
                .await
                .expect("both callers return once the run finishes");
        if expected == Status::Ready {
            let ra = ra.expect("A succeeds");
            let rb = rb.expect("B succeeds");
            assert_eq!(ra.get().await.expect("value").try_into_string().expect("text"), "x");
            assert_eq!(rb.get().await.expect("value").try_into_string().expect("text"), "x");
        }
        assert_eq!(asset.status().await, expected);
        assert_eq!(gate.entered(), 1, "the waiter must not run the command again");
    }

    #[tokio::test]
    async fn inline_waiter_returns_when_runner_succeeds() {
        waiter_returns_when_runner_finishes(SlowFirst::Ok, false, Status::Ready).await;
    }

    #[tokio::test]
    async fn inline_waiter_returns_when_runner_fails() {
        waiter_returns_when_runner_finishes(SlowFirst::Err, false, Status::Error).await;
    }

    #[tokio::test]
    async fn inline_waiter_returns_when_run_is_cancelled() {
        waiter_returns_when_runner_finishes(SlowFirst::Ok, true, Status::Cancelled).await;
    }

    /// AC-4: status changes and progress while B is parked do not make B run the command.
    #[tokio::test]
    async fn inline_waiter_ignores_intermediate_notifications() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        for status in [Status::Dependencies, Status::Processing] {
            asset.set_status(status).await?;
            let _ = asset
                .data
                .read()
                .await
                .notification_tx
                .send(AssetNotificationMessage::StatusChanged(status));
            assert!(futures::poll!(b.as_mut()).is_pending());
        }
        let _ = asset.data.read().await.notification_tx.send(
            AssetNotificationMessage::PrimaryProgressUpdated(ProgressEntry::tick(
                "Working".to_string(),
            )),
        );
        assert!(futures::poll!(b.as_mut()).is_pending());
        assert!(futures::poll!(a.as_mut()).is_pending());
        assert_eq!(gate.entered(), 1);
        gate.release.notify_one();
        let (ra, rb) = tokio::time::timeout(WAITER_TIMEOUT, async { futures::join!(a, b) })
            .await
            .expect("both callers return once the run finishes");
        assert_eq!(ra?.get().await?.try_into_string()?, "x");
        assert_eq!(rb?.get().await?.try_into_string()?, "x");
        assert_eq!(gate.entered(), 1);
        Ok(())
    }

    /// AC-5: B and C are parked and A is dropped; exactly one of them runs the command.
    #[tokio::test]
    async fn inline_two_waiters_one_takes_over() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let mut c = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(c.as_mut()).is_pending());
        drop(a);
        let (rb, rc) = tokio::time::timeout(WAITER_TIMEOUT, async { futures::join!(b, c) })
            .await
            .expect("both parked callers return");
        assert_eq!(rb?.get().await?.try_into_string()?, "y");
        let rc = rc?;
        assert_eq!(rc.get().await?.try_into_string()?, "y");
        assert_eq!(rc.status().await, Status::Ready);
        assert_eq!(gate.entered(), 2);
        Ok(())
    }

    /// A run dropped and then removed before the parked caller is polled again is not re-run:
    /// removal is terminal even though the repair left the asset claimable.
    #[tokio::test]
    async fn inline_waiter_does_not_rerun_a_removed_asset() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        drop(a);
        assert_eq!(asset.status().await, Status::Recipe);
        asset.notify_removed().await;
        let _ = tokio::time::timeout(WAITER_TIMEOUT, b)
            .await
            .expect("removal releases the parked caller");
        assert_eq!(gate.entered(), 1, "a removed asset is not run again");
        Ok(())
    }

    // `inline-run-claim-repair-under-lock-contention`: the dropped claim cannot take the lock.

    /// AC-1: A is dropped while another task reads the asset; the parked B still takes over.
    #[tokio::test]
    async fn inline_waiter_takes_over_run_dropped_under_contention() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        let guard = asset.data.read().await;
        drop(a);
        drop(guard);
        let taken = tokio::time::timeout(WAITER_TIMEOUT, b)
            .await
            .expect("the parked caller must take over a run whose repair was skipped")?;
        assert_eq!(taken.get().await?.try_into_string()?, "y");
        assert_eq!(taken.status().await, Status::Ready);
        assert_eq!(gate.entered(), 2);
        Ok(())
    }

    /// AC-2: with nobody parked, the next caller runs an asset whose repair was skipped.
    #[tokio::test]
    async fn inline_later_caller_runs_asset_whose_repair_was_skipped() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let asset = gate.asset();
        let guard = asset.data.read().await;
        drop(a);
        drop(guard);
        let later = tokio::time::timeout(WAITER_TIMEOUT, m.get_asset(&query))
            .await
            .expect("a later caller must run the asset")?;
        assert_eq!(later.get().await?.try_into_string()?, "y");
        assert_eq!(gate.entered(), 2);
        Ok(())
    }

    /// AC-3: tasks reading the asset's status during a live run do not cause a second run.
    #[tokio::test]
    async fn inline_status_readers_do_not_cause_a_second_run() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        for _ in 0..5 {
            assert_eq!(asset.status().await, Status::Processing);
            assert!(futures::poll!(b.as_mut()).is_pending());
            assert!(futures::poll!(a.as_mut()).is_pending());
        }
        gate.release.notify_one();
        let (ra, rb) = tokio::time::timeout(WAITER_TIMEOUT, async { futures::join!(a, b) })
            .await
            .expect("both callers return once the run finishes");
        assert_eq!(ra?.get().await?.try_into_string()?, "x");
        assert_eq!(rb?.get().await?.try_into_string()?, "x");
        assert_eq!(gate.entered(), 1);
        Ok(())
    }

    /// AC-5: a skipped repair followed by removal does not re-run the asset.
    #[tokio::test]
    async fn inline_waiter_does_not_rerun_removed_asset_after_skipped_repair() -> Result<(), Error>
    {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        let asset = gate.asset();
        let guard = asset.data.read().await;
        drop(a);
        drop(guard);
        asset.notify_removed().await;
        let _ = tokio::time::timeout(WAITER_TIMEOUT, b)
            .await
            .expect("removal releases the parked caller");
        assert_eq!(gate.entered(), 1, "a removed asset is not run again");
        Ok(())
    }

    /// AC-6: removing the asset still releases a parked caller.
    #[tokio::test]
    async fn inline_waiter_released_by_removal() -> Result<(), Error> {
        let gate = SlowGate::new(SlowFirst::Ok);
        let envref = slow_env(gate.clone());
        let m = envref.get_asset_manager();
        let query = parse_query("slow")?;
        let mut a = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(a.as_mut()).is_pending());
        let mut b = Box::pin(m.get_asset(&query));
        assert!(futures::poll!(b.as_mut()).is_pending());
        gate.asset().notify_removed().await;
        let _ = tokio::time::timeout(WAITER_TIMEOUT, b)
            .await
            .expect("removal releases the parked caller");
        assert_eq!(gate.entered(), 1);
        Ok(())
    }
}

#[cfg(test)]
mod stored_walk_tests {
    //! The stored-records walk, `AssetManager::stored_dependency_state`
    //! (`specs/design/dependency-chain-analysis-cost/`, Phase 3 U15-U25).
    use super::*;
    use crate::context::SimpleEnvironment;
    use crate::metadata::{DependencyKey, DependencyRecord, MetadataRecord, Version};
    use crate::parse::parse_key;
    use crate::store::{AsyncMemoryStore, AsyncStore};
    use crate::value::Value;

    type TestEnv = SimpleEnvironment<Value>;
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn env() -> EnvRef<TestEnv> {
        let mut env = TestEnv::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.to_ref()
    }

    fn dk(name: &str) -> DependencyKey {
        DependencyKey::from(&parse_key(name).expect("key"))
    }

    fn command() -> DependencyKey {
        DependencyKey::new("ns-dep/command_impl---make_text")
    }

    /// Store `name` as an earlier run would have left it.
    async fn stored(
        envref: &EnvRef<TestEnv>,
        name: &str,
        version: u128,
        status: Status,
        records: &[(DependencyKey, u128)],
    ) -> TestResult {
        let mut mr = MetadataRecord::new();
        mr.status = status;
        mr.version = Some(Version::new(version));
        mr.dependencies = records
            .iter()
            .map(|(key, version)| DependencyRecord::new(key.clone(), Version::new(*version)))
            .collect();
        envref
            .get_async_store()
            .set(&parse_key(name)?, b"bytes", &Metadata::MetadataRecord(mr))
            .await?;
        Ok(())
    }

    /// `d/a` <- `d/b` <- `d/c`, with `d/a` built by `make_text` impl version 1.
    async fn stored_chain(envref: &EnvRef<TestEnv>) -> TestResult {
        stored(envref, "d/a.txt", 1, Status::Ready, &[(command(), 1)]).await?;
        stored(envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1)]).await?;
        stored(envref, "d/c.txt", 3, Status::Ready, &[(dk("d/b.txt"), 2)]).await?;
        Ok(())
    }

    async fn state(envref: &EnvRef<TestEnv>, name: &str) -> StoredDependencyState {
        envref.get_asset_manager().stored_dependency_state(&dk(name)).await
    }

    async fn known(envref: &EnvRef<TestEnv>, key: &DependencyKey) -> Option<Version> {
        envref.get_asset_manager().dependency_manager().get_version(key).await
    }

    #[tokio::test]
    async fn stored_state_known_short_circuits() -> TestResult {
        let envref = env();
        let dm_key = dk("d/a.txt");
        envref.get_asset_manager().dependency_manager().register_version(&dm_key, Version::new(5)).await;
        // Nothing is stored: a known version is the answer, without reading the store.
        assert_eq!(state(&envref, "d/a.txt").await, StoredDependencyState::Known(Version::new(5)));
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_confirms_and_registers() -> TestResult {
        let envref = env();
        envref.get_asset_manager().dependency_manager().register_version(&command(), Version::new(1)).await;
        stored_chain(&envref).await?;
        assert_eq!(state(&envref, "d/c.txt").await, StoredDependencyState::Confirmed(Version::new(3)));
        for (name, version) in [("d/a.txt", 1), ("d/b.txt", 2), ("d/c.txt", 3)] {
            assert_eq!(known(&envref, &dk(name)).await, Some(Version::new(version)), "{name}");
        }
        // Registered once: the second answer comes from the manager.
        assert_eq!(state(&envref, "d/c.txt").await, StoredDependencyState::Known(Version::new(3)));
        // The edges were loaded too: expiring the root reaches the end of the chain.
        let expired = envref.get_asset_manager().dependency_manager().expire(&dk("d/a.txt")).await;
        assert!(expired.keys.iter().any(|k| k.key == dk("d/c.txt")));
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_detects_deep_command_change() -> TestResult {
        let envref = env();
        envref.get_asset_manager().dependency_manager().register_version(&command(), Version::new(2)).await;
        stored_chain(&envref).await?;
        assert_eq!(
            state(&envref, "d/c.txt").await,
            StoredDependencyState::Stale { version: Version::new(3), dependency: command() }
        );
        // Stale registers nothing.
        for name in ["d/a.txt", "d/b.txt", "d/c.txt"] {
            assert_eq!(known(&envref, &dk(name)).await, None, "{name}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_detects_deep_expired_status() -> TestResult {
        let envref = env();
        stored(&envref, "d/a.txt", 1, Status::Expired, &[]).await?;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1)]).await?;
        stored(&envref, "d/c.txt", 3, Status::Ready, &[(dk("d/b.txt"), 2)]).await?;
        assert_eq!(
            state(&envref, "d/c.txt").await,
            StoredDependencyState::Stale { version: Version::new(3), dependency: dk("d/a.txt") }
        );
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_recipe_status_vouches_for_dependents() -> TestResult {
        let envref = env();
        // A computed value removed with its version kept does not block, as on the fast track.
        stored(&envref, "d/a.txt", 1, Status::Recipe, &[]).await?;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1)]).await?;
        assert_eq!(state(&envref, "d/b.txt").await, StoredDependencyState::Confirmed(Version::new(2)));
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_record_cycle_terminates() -> TestResult {
        let envref = env();
        stored(&envref, "d/a.txt", 1, Status::Ready, &[(dk("d/b.txt"), 2)]).await?;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1)]).await?;
        // A cycle cannot be confirmed: the key that closes it is unresolvable, so it is stale.
        assert!(matches!(state(&envref, "d/a.txt").await, StoredDependencyState::Stale { .. }));
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_absent_is_unresolvable() -> TestResult {
        let envref = env();
        assert_eq!(state(&envref, "d/none.txt").await, StoredDependencyState::Unresolvable);
        // A missing intermediate makes its dependent stale.
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/none.txt"), 1)]).await?;
        assert_eq!(
            state(&envref, "d/b.txt").await,
            StoredDependencyState::Stale { version: Version::new(2), dependency: dk("d/none.txt") }
        );
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_known_uses_matches() -> TestResult {
        let envref = env();
        let dm = envref.get_asset_manager();
        dm.dependency_manager().register_version(&dk("d/a.txt"), Version::new(1)).await;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1)]).await?;
        assert_eq!(state(&envref, "d/b.txt").await, StoredDependencyState::Confirmed(Version::new(2)));
        dm.dependency_manager().register_version(&dk("d/x.txt"), Version::new(9)).await;
        stored(&envref, "d/y.txt", 2, Status::Ready, &[(dk("d/x.txt"), 1)]).await?;
        assert_eq!(
            state(&envref, "d/y.txt").await,
            StoredDependencyState::Stale { version: Version::new(2), dependency: dk("d/x.txt") }
        );
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_confirmed_uses_equality() -> TestResult {
        let envref = env();
        // A stored 0 is no durable version: it does not vouch for a concrete record.
        stored(&envref, "d/a.txt", 0, Status::Ready, &[]).await?;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 5)]).await?;
        assert!(matches!(state(&envref, "d/b.txt").await, StoredDependencyState::Stale { .. }));
        Ok(())
    }

    #[tokio::test]
    async fn stored_state_unknown_and_unresolvable_records_compatible() -> TestResult {
        let envref = env();
        stored(
            &envref,
            "d/b.txt",
            2,
            Status::Ready,
            &[
                (dk("d/missing.txt"), 0),
                (DependencyKey::new("ns-dep/command_impl---unversioned"), 3),
            ],
        )
        .await?;
        assert_eq!(state(&envref, "d/b.txt").await, StoredDependencyState::Confirmed(Version::new(2)));
        Ok(())
    }

    /// A recipe record is resolved from the recipe provider: it holds while the recipe's version
    /// is the recorded one (here: no recipe, both times), and breaks when it is not.
    #[tokio::test]
    async fn stored_state_recipe_record_compares_the_recipe_version() -> TestResult {
        let envref = env();
        let own = DependencyKey::from_recipe_key(&parse_key("d/b.txt")?);
        let mut mr = MetadataRecord::new();
        mr.status = Status::Ready;
        mr.version = Some(Version::new(2));
        mr.dependencies = vec![DependencyRecord::new(own, crate::recipes::recipe_version(None))];
        envref
            .get_async_store()
            .set(&parse_key("d/b.txt")?, b"bytes", &Metadata::MetadataRecord(mr))
            .await?;
        assert_eq!(state(&envref, "d/b.txt").await, StoredDependencyState::Confirmed(Version::new(2)));
        stored(&envref, "d/c.txt", 2, Status::Ready, &[(DependencyKey::from_recipe_key(&parse_key("d/c.txt")?), 4)]).await?;
        assert!(matches!(state(&envref, "d/c.txt").await, StoredDependencyState::Stale { .. }));
        Ok(())
    }

    /// Fails every read, as an unreachable backend does.
    struct FailingStore;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncStore for FailingStore {
        async fn get(&self, _key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            Err(Error::general_error("unreachable backend".to_owned()))
        }
        async fn set_metadata(&self, _key: &Key, _metadata: &Metadata) -> Result<(), Error> {
            Err(Error::general_error("unreachable backend".to_owned()))
        }
        async fn contains(&self, _key: &Key) -> Result<bool, Error> {
            Err(Error::general_error("unreachable backend".to_owned()))
        }
    }

    #[tokio::test]
    async fn stored_state_store_error_is_unresolvable() -> TestResult {
        let mut env = TestEnv::new();
        env.with_async_store(Box::new(FailingStore));
        let envref = env.to_ref();
        assert_eq!(state(&envref, "d/a.txt").await, StoredDependencyState::Unresolvable);
        Ok(())
    }

    #[tokio::test]
    async fn old_transitive_records_load_and_cascade() -> TestResult {
        let envref = env();
        envref.get_asset_manager().dependency_manager().register_version(&command(), Version::new(1)).await;
        stored(&envref, "d/a.txt", 1, Status::Ready, &[(command(), 1)]).await?;
        stored(&envref, "d/b.txt", 2, Status::Ready, &[(dk("d/a.txt"), 1), (command(), 1)]).await?;
        // Written before records became direct: `c` also records `a` and the command.
        stored(
            &envref,
            "d/c.txt",
            3,
            Status::Ready,
            &[(dk("d/b.txt"), 2), (dk("d/a.txt"), 1), (command(), 1)],
        )
        .await?;
        assert_eq!(state(&envref, "d/c.txt").await, StoredDependencyState::Confirmed(Version::new(3)));
        let expired = envref.get_asset_manager().dependency_manager().expire(&dk("d/a.txt")).await;
        assert!(expired.keys.iter().any(|k| k.key == dk("d/c.txt")));
        Ok(())
    }

    #[tokio::test]
    async fn stored_walk_handles_a_deep_chain() -> TestResult {
        let envref = env();
        stored(&envref, "d/l0.txt", 1, Status::Ready, &[]).await?;
        for i in 1..=1500u128 {
            stored(&envref, &format!("d/l{i}.txt"), i + 1, Status::Ready, &[(dk(&format!("d/l{}.txt", i - 1)), i)])
                .await?;
        }
        assert_eq!(
            state(&envref, "d/l1500.txt").await,
            StoredDependencyState::Confirmed(Version::new(1501))
        );
        Ok(())
    }
    /// The re-check after an uncached write expires only the revision this asset wrote: a copy
    /// that replaced it in the store (here an `Override` with other dependencies) is left alone,
    /// and the asset's own copy is expired.
    #[tokio::test]
    async fn uncached_recheck_expires_only_the_written_revision() -> TestResult {
        let envref = env();
        let key = parse_key("recheck/u.txt")?;
        let src = DependencyKey::new("-R/recheck/src.txt");
        let manager = envref.get_asset_manager();
        let _ = manager
            .dependency_manager()
            .register_version(&src, Version::new(2))
            .await;

        let mut record = MetadataRecord::new();
        record.status = Status::Ready;
        record.cached = Some(false);
        record.version = Some(Version::new(7));
        record.dependencies = vec![DependencyRecord::new(src.clone(), Version::new(1))];
        let asset =
            AssetData::<TestEnv>::new(9801, key.clone().into(), Some(key.clone()), envref.clone())
                .to_ref();
        {
            let mut lock = asset.data.write().await;
            lock.status = Status::Ready;
            lock.metadata = Metadata::MetadataRecord(record.clone());
        }
        let store = envref.get_async_store();

        let mut replacement = MetadataRecord::new();
        replacement.status = Status::Override;
        replacement.version = Some(Version::new(9));
        store
            .set(&key, b"override", &Metadata::MetadataRecord(replacement))
            .await?;
        asset.expire_written_copy_if_inputs_superseded().await;
        assert_eq!(store.get_metadata(&key).await?.status(), Status::Override);

        store
            .set(&key, b"written", &Metadata::MetadataRecord(record))
            .await?;
        asset.expire_written_copy_if_inputs_superseded().await;
        assert_eq!(store.get_metadata(&key).await?.status(), Status::Expired);
        Ok(())
    }
}

#[cfg(test)]
mod key_without_recipe_tests {
    //! What a key answers when the store cannot serve it and no recipe makes it
    //! (`specs/design/key-without-recipe-answer/`).
    use super::*;
    use crate::command_metadata::CommandKey;
    use crate::context::{ImmediateEnvironment, SimpleEnvironment};
    use crate::metadata::MetadataRecord;
    use crate::parse::parse_key;
    use crate::store::{AsyncMemoryStore, AsyncStore};
    use crate::value::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn store_undeclared_format_record(
        env: &SimpleEnvironment<Value>,
        key: &Key,
        bytes: &[u8],
        type_identifier: &str,
        data_format: Option<&str>,
    ) {
        let mut metadata = MetadataRecord::new();
        metadata.with_key(key.clone());
        metadata.with_type_identifier(type_identifier.to_owned());
        metadata.data_format = data_format.map(str::to_owned);
        metadata.with_status(Status::Source);
        env.get_async_store()
            .set(key, bytes, &Metadata::MetadataRecord(metadata))
            .await
            .expect("set");
    }

    /// A memory store with `x.txt` made by `mk`, plus whatever `files` adds.
    async fn no_recipe_store(files: &[(&str, &[u8])]) -> AsyncMemoryStore {
        let store = AsyncMemoryStore::new(&Key::new());
        store
            .set(
                &parse_key("recipes.yaml").expect("key"),
                b"recipes:\n  - query: mk/x.txt\n",
                &Metadata::new(),
            )
            .await
            .expect("set recipes");
        for (k, v) in files {
            store
                .set(&parse_key(k).expect("key"), v, &Metadata::new())
                .await
                .expect("set");
        }
        store
    }

    fn no_recipe_env(store: AsyncMemoryStore) -> (EnvRef<SimpleEnvironment<Value>>, Arc<AtomicUsize>) {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(store));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        env.command_registry
            .register_command(CommandKey::new_name("mk"), move |_, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(Value::from("made"))
            })
            .expect("register mk");
        (env.to_ref(), calls)
    }

    /// The error an evaluated key failed with.
    async fn key_failure<E: Environment>(envref: &EnvRef<E>, key: &str) -> Error {
        let state = envref
            .get_asset_manager()
            .get(&parse_key(key).expect("key"))
            .await
            .expect("get")
            .get()
            .await
            .expect("a failure is an Error state");
        assert_eq!(state.metadata.status(), Status::Error, "{key}");
        state.metadata.error_result().expect_err("an Error state carries its error")
    }

    #[tokio::test]
    async fn missing_key_without_recipe_is_asset_not_found() {
        let (envref, calls) = no_recipe_env(no_recipe_store(&[]).await);
        let error = key_failure(&envref, "data/missing.txt").await;
        assert_eq!(error.error_type, ErrorType::AssetNotFound, "{}", error.message);
        assert!(error.error_type.is(ErrorCategory::NotFound));
        assert_eq!(error.key.as_deref(), Some("data/missing.txt"));
        assert!(error.message.contains("no recipe produces it"), "{}", error.message);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn metadata_only_key_without_recipe_is_asset_not_found() {
        let store = no_recipe_store(&[]).await;
        let key = parse_key("y.txt").expect("key");
        let mut record = MetadataRecord::new();
        record.with_key(key.clone());
        record.with_status(Status::Ready);
        store
            .set_metadata(&key, &Metadata::MetadataRecord(record))
            .await
            .expect("set_metadata");
        let (envref, _) = no_recipe_env(store);
        let error = key_failure(&envref, "y.txt").await;
        assert_eq!(error.error_type, ErrorType::AssetNotFound, "{}", error.message);
        assert_eq!(error.key.as_deref(), Some("y.txt"));
    }

    #[tokio::test]
    async fn get_asset_info_of_unmakeable_key_is_asset_not_found() {
        let (envref, _) = no_recipe_env(no_recipe_store(&[]).await);
        let manager = envref.get_asset_manager();
        let key = parse_key("nothing.txt").expect("key");
        let error = manager.get_asset_info(&key).await.expect_err("nothing to describe");
        assert_eq!(error.error_type, ErrorType::AssetNotFound);
        let error = manager.remove(&key).await.expect_err("nothing to remove");
        assert_eq!(error.error_type, ErrorType::AssetNotFound);
    }

    #[tokio::test]
    async fn removedir_of_absent_key_stays_key_not_found() {
        let (envref, _) = no_recipe_env(no_recipe_store(&[]).await);
        let error = envref
            .get_asset_manager()
            .removedir(&parse_key("nodir").expect("key"))
            .await
            .expect_err("no such directory");
        assert_eq!(error.error_type, ErrorType::KeyNotFound);
    }

    #[tokio::test]
    async fn degraded_stored_value_without_recipe_names_the_type() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(no_recipe_store(&[]).await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        let key = parse_key("o/obj").expect("key");
        store_undeclared_format_record(&env, &key, b"opaque", "test.Unregistered", None).await;
        let envref = env.to_ref();
        // `get_any_status` (asked before anything is live) and the evaluation answer the same.
        let same = envref
            .get_asset_manager()
            .get_any_status(&key)
            .await
            .expect_err("degraded");
        let error = key_failure(&envref, "o/obj").await;
        assert_eq!(error.error_type, ErrorType::AssetNotSupported, "{}", error.message);
        assert!(error.error_type.is(ErrorCategory::KeyedAsset));
        assert!(error.message.contains("test.Unregistered"), "{}", error.message);
        assert!(error.message.contains("not registered"), "{}", error.message);
        assert_eq!(error.key.as_deref(), Some("o/obj"));
        assert_eq!(same.error_type, ErrorType::AssetNotSupported);
        assert_eq!(same.message, error.message);
    }

    #[tokio::test]
    async fn corrupt_stored_value_without_recipe_reports_the_read_error() {
        let mut env: SimpleEnvironment<Value> = SimpleEnvironment::new();
        env.with_async_store(Box::new(no_recipe_store(&[]).await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        let key = parse_key("n.json").expect("key");
        store_undeclared_format_record(&env, &key, b"not json {", "I64", Some("json")).await;
        let envref = env.to_ref();
        let error = key_failure(&envref, "n.json").await;
        assert_ne!(error.error_type, ErrorType::AssetNotFound, "{}", error.message);
        assert!(!error.message.contains("No recipe"), "{}", error.message);
        assert_eq!(error.key.as_deref(), Some("n.json"));
    }

    #[tokio::test]
    async fn stored_error_status_without_recipe_reports_the_stored_error() {
        let store = no_recipe_store(&[]).await;
        let key = parse_key("failed.txt").expect("key");
        let mut record = MetadataRecord::new();
        record.with_key(key.clone());
        record.with_type_identifier("Text".to_owned());
        record.with_status(Status::Error);
        record.add_log_entry(crate::metadata::LogEntry::error(
            "the original failure".to_string(),
        ));
        store
            .set(&key, b"x", &Metadata::MetadataRecord(record))
            .await
            .expect("set");
        let (envref, _) = no_recipe_env(store);
        let error = key_failure(&envref, "failed.txt").await;
        assert!(!error.message.contains("No recipe"), "{}", error.message);
        assert_eq!(error.key.as_deref(), Some("failed.txt"));
    }

    #[tokio::test]
    async fn missing_key_with_recipe_still_evaluates() {
        let (envref, calls) = no_recipe_env(no_recipe_store(&[]).await);
        let state = envref
            .get_asset_manager()
            .get(&parse_key("x.txt").expect("key"))
            .await
            .expect("get")
            .get()
            .await
            .expect("value");
        assert_eq!(state.try_into_string().expect("text"), "made");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn directory_key_with_recipe_is_asset_not_supported() {
        // `x.txt` is both a store directory and a recipe's key.
        let store = no_recipe_store(&[("x.txt/inner.txt", b"i")]).await;
        let (envref, calls) = no_recipe_env(store);
        let error = key_failure(&envref, "x.txt").await;
        assert_eq!(error.error_type, ErrorType::AssetNotSupported, "{}", error.message);
        assert!(error.message.contains("directory"), "{}", error.message);
        assert_eq!(error.key.as_deref(), Some("x.txt"));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "the recipe is not run");
        let store = envref.get_async_store();
        assert!(store.is_dir(&parse_key("x.txt").expect("key")).await.expect("is_dir"));
    }

    async fn directory_state_checks<E: Environment>(envref: EnvRef<E>) {
        let manager = envref.get_asset_manager();
        let data = parse_key("data").expect("key");
        let asset = manager.get(&data).await.expect("get");
        let state = asset.get().await.expect("a directory state");
        assert_eq!(state.metadata.status(), Status::Directory);
        assert_eq!(state.metadata.key().expect("key"), Some(data.clone()));
        assert!(state.metadata.is_dir());
        assert!(state.is_none(), "a directory holds no value");
        let children = |state: &State<E::Value>| -> Vec<String> {
            match &*state.metadata {
                Metadata::MetadataRecord(record) => record
                    .children
                    .iter()
                    .filter_map(|c| c.filename.clone())
                    .collect(),
                Metadata::LegacyMetadata(_) => Vec::new(),
            }
        };
        assert!(children(&state).contains(&"a.txt".to_string()), "{:?}", children(&state));

        // A write below it, then a new request: a new asset, re-read, and nothing stored at `data`.
        envref
            .get_async_store()
            .set(&parse_key("data/b.txt").expect("key"), b"b", &Metadata::new())
            .await
            .expect("set");
        let again = manager.get(&data).await.expect("get");
        assert_ne!(again.id(), asset.id(), "a directory asset is never reused");
        let state = again.get().await.expect("a directory state");
        assert_eq!(state.metadata.status(), Status::Directory);
        assert!(children(&state).contains(&"b.txt".to_string()), "{:?}", children(&state));
        assert!(envref
            .get_async_store()
            .get(&data)
            .await
            .is_err_and(|e| e.error_type == ErrorType::KeyNotFound));
    }

    #[tokio::test]
    async fn directory_key_gives_a_directory_state() {
        let (envref, calls) = no_recipe_env(no_recipe_store(&[("data/a.txt", b"a")]).await);
        directory_state_checks(envref).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no job runs for a directory");
    }

    #[tokio::test]
    async fn immediate_manager_directory_key_gives_a_directory_state() {
        let mut env: ImmediateEnvironment<Value> = ImmediateEnvironment::new();
        env.with_async_store(Box::new(no_recipe_store(&[("data/a.txt", b"a")]).await));
        env.with_recipe_provider(Box::new(crate::recipes::DefaultRecipeProvider::new()));
        directory_state_checks(env.to_ref()).await;
    }
}

#[cfg(test)]
mod closure_asset_tests {
    //! The closure-asset paths an integration test cannot reach (`specs/design/ad-hoc-closure-asset/`).
    use super::*;
    use crate::context::SimpleEnvironment;
    use crate::value::Value;

    /// A dropped inline run that could not take the lock is ended by the next `status` read, so an
    /// observer that follows the asset by notifications and status, and never reads its value,
    /// still sees it end.
    #[tokio::test]
    async fn abandoned_inline_closure_run_is_ended_by_status() {
        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let closure = envref
            .get_asset_manager()
            .closure_asset("abandoned")
            .expect("a closure asset");
        let asset = closure.asset().clone();
        let mut rx = asset.subscribe_to_notifications().await;
        let mut run = Box::pin(closure.run_inline(
            |_context| async move {
                std::future::pending::<()>().await;
                Ok((Value::none(), ()))
            },
            None,
        ));
        assert!(futures::poll!(run.as_mut()).is_pending());
        assert_eq!(asset.status().await, Status::Processing);
        // Another task holds the lock while the run is dropped: `Drop` can only mark it.
        let guard = asset.data.read().await;
        rx.mark_unchanged();
        drop(run);
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed())
            .await
            .expect("the drop wakes observers")
            .expect("the sender is alive");
        assert_eq!(asset.status().await, Status::Cancelled);
    }
}
