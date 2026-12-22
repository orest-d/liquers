//! Environment construction: asset-manager kinds, and the builder that assembles an environment.
//!
//! # Why a builder
//!
//! An [`Environment`] owns its [`AssetManager`], and the manager needs an [`EnvRef`] back to that
//! environment — a construction cycle. Breaking it requires one deferred slot somewhere, and the
//! question is only who is allowed to observe the environment while that slot is empty. Before
//! this module the answer was "anybody": `to_ref` installed the back-reference and *spawned* an
//! async startup task, then returned, so a caller could evaluate against a manager whose command
//! versions had not been registered yet (`QUEUED-MANAGER-STARTUP-READINESS`).
//!
//! [`Environment::try_to_ref`] now owns the whole sequence and nothing escapes it early. This
//! module adds the configuration surface on top: [`EnvironmentBuilder`] collects services, builds
//! a [`GenericEnvironment`], and delegates to that same sequence — so there is one readiness
//! guarantee with one implementation, reached through two supported doors.
//!
//! # Choosing a manager
//!
//! [`AssetManagerKind`] selects the execution model as a type parameter rather than a value. It
//! has to be a *marker* rather than the manager type itself: the manager is parameterized by the
//! environment (`DefaultAssetManager<E>` where `E` owns an `Arc<DefaultAssetManager<E>>`), so
//! naming it directly produces an infinitely recursive type. A kind that is not parameterized by
//! `E` breaks the recursion and carries the manager as a generic associated type.
//!
//! # Main components
//!
//! - [`EnvironmentBuilder`]: collects the store, recipe providers, commands and options, and
//!   [`build`](EnvironmentBuilder::build)s a started environment.
//! - [`AssetManagerKind`] with [`Queued`] (native, job queue) and [`Inline`] (spawn-free, wasm32);
//!   [`DefaultKind`] picks the one for the target.
//! - [`AssetManagerOptions`]: the manager's policies, also read from the `assets:` section of a
//!   configuration document: job capacity, dependency audit, version verification, external
//!   changes, caching strategies, and the stale-run policy's cancel time window
//!   ([`AssetManagerOptions::stale_run_cancel_window`]; a run whose recipe or input changed is
//!   cancelled inside it and left to finish `Expired` after it).
//!
//! # Where it is used
//!
//! Every host builds its environment here: `liquers-lib`'s `DefaultEnvironment`, `liquers-axum`,
//! `liquers-py`'s `Environment` and `liquers-web` (with [`Inline`]). Tests use it to pick a
//! manager kind and its options.
//!
//! # Related concepts
//!
//! - [`crate::environment_config`]: the configuration document whose `assets:` section
//!   deserializes into [`AssetManagerOptions`].
//! - [`crate::assets`]: what the options govern, including §A run that goes stale of
//!   `specs/reference/ASSETS.md`.
//! - [`crate::context::Environment::try_to_ref`]: the readiness sequence the builder delegates to.
//!
//! # Examples
//!
//! ```
//! # use std::time::Duration;
//! # use liquers_core::assets::AssetManager;
//! # use liquers_core::environment_builder::{AssetManagerOptions, EnvironmentBuilder};
//! # use liquers_core::value::Value;
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Let a superseded run that has been going for 30 s or more finish instead of cancelling it.
//! let window = Duration::from_secs(30);
//! let options = AssetManagerOptions::default().with_stale_run_cancel_window(window);
//! let envref = EnvironmentBuilder::<Value>::new()
//!     .with_asset_manager_options(options)
//!     .build()?;
//! assert!(envref.get_asset_manager().is_started());
//! assert_eq!(envref.get_asset_manager().stale_run_cancel_window(), window);
//! # Ok(()) }
//! ```

use std::marker::PhantomData;
use std::sync::Arc;

use crate::assets::AssetManager;
pub use crate::cache_strategy::CacheStrategy;
use crate::commands::{CommandRegistry, PayloadType};
use crate::assets::ExternalChangePolicy;
use crate::context::{EnvRef, Environment, GenericEnvironment};
use crate::error::Error;
use crate::issue_report::IssueReport;
use crate::recipes::{
    core_recipe_provider_factory, expand_recipes, AsyncRecipeProvider,
    ChainedRecipeProviderFactory, RecipeProviderChain, RecipeProviderChoice, RecipeProviderEntry,
    RecipeProviderFactory, RecipesConfig,
};
use crate::store::AsyncStore;
use crate::store_config::StoreRouterConfig;
use crate::store_factory::{StoreFactory, StoreRouterBuilder};
use crate::type_system::TypeRegistry;
use crate::value::ValueInterface;

/// Per-manager construction settings.
///
/// Every field is optional, and a kind returns an error for a field it cannot honour rather than
/// dropping it: `job_capacity` set against an inline environment is a configuration mistake, not a
/// no-op, and silently ignoring it would make the mistake invisible.
///
/// Serde-able so [`crate::environment_config::EnvironmentConfig`] can carry it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManagerOptions {
    /// Job-queue capacity for a queued kind. Defaults to the manager's own default (four).
    ///
    /// Must be at least 1. Zero is rejected at build time rather than treated as "no limit":
    /// the queue starts work only while `running_count < capacity`, so zero would accept
    /// evaluations and never run them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_capacity: Option<usize>,
    /// When recorded dependency versions are verified. Default: [`DependencyAuditPolicy::Explicit`].
    #[serde(default, skip_serializing_if = "DependencyAuditPolicy::is_explicit")]
    pub dependency_audit: DependencyAuditPolicy,
    /// Whether stored bytes are re-hashed on read. Default: [`VersionVerification::OnRead`].
    #[serde(default, skip_serializing_if = "VersionVerification::is_on_read")]
    pub verify_versions: VersionVerification,
    /// What a version mismatch on a recipe-backed value means. Default: `UserInput`.
    #[serde(default, skip_serializing_if = "ExternalChangePolicy::is_user_input")]
    pub external_change: ExternalChangePolicy,
    /// Caching strategy of a keyed asset whose recipe states none (`cached:` absent or
    /// `default`). Default: [`CacheStrategy::All`]. See [`crate::cache_strategy`].
    #[serde(default, skip_serializing_if = "CacheStrategy::is_all")]
    pub recipe_cache_strategy: CacheStrategy,
    /// Caching strategy of a top-level non-keyed (ad-hoc) query. Default: [`CacheStrategy::All`].
    /// `none` keeps anonymous queries from adding to the cache while they still reuse what the
    /// recipes cached.
    #[serde(default, skip_serializing_if = "CacheStrategy::is_all")]
    pub query_cache_strategy: CacheStrategy,
    /// Whether predecessor boundaries are cut at all. `false` gives fully expanded plans and so
    /// reuses no intermediate — a debugging aid, to check whether a cut changes a result. Read it
    /// through [`Self::cut_predecessors`]: an `Option` because this type derives `Default`, and a
    /// plain `bool` would default to "never cut".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut_predecessors: Option<bool>,
    /// The stale-run policy's cancel time window, in milliseconds. When a recipe or input change
    /// reaches a running keyed asset, a run that started less than this ago is cancelled; an
    /// older one is detached and allowed to finish as `Expired`, writing nothing
    /// (`specs/design/cancel-superseded-evaluations/`). `None` means
    /// [`DEFAULT_STALE_RUN_CANCEL_WINDOW_MS`]; `Some(0)` detaches every started run. An integer,
    /// so this type keeps its `Eq`. Read it through [`Self::stale_run_cancel_window`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_run_cancel_window_ms: Option<u64>,
}

/// The default of [`AssetManagerOptions::stale_run_cancel_window_ms`]: ten seconds.
pub const DEFAULT_STALE_RUN_CANCEL_WINDOW_MS: u64 = 10_000;

/// When recorded dependency versions are verified against current ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyAuditPolicy {
    /// Only when `trigger_dependency_audit*` is called. The default (and the behaviour before
    /// policies existed), and the choice for exploratory work where intermediates are deleted by
    /// hand.
    #[default]
    Explicit,
    /// Also when a keyed asset is loaded from the store (`try_fast_track`): each recorded
    /// dependency the manager holds no version for is resolved, and a mismatch or a missing current
    /// version refuses the fast track, so the asset is recomputed. The strict service.
    OnLoad,
}

impl DependencyAuditPolicy {
    /// True for the default; used by `skip_serializing_if`.
    pub fn is_explicit(&self) -> bool {
        matches!(self, DependencyAuditPolicy::Explicit)
    }
}

/// Whether stored bytes are re-hashed and compared with their recorded version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionVerification {
    /// Never re-hash; outside edits go unnoticed (the behaviour before verification existed).
    Off,
    /// Re-hash wherever the manager has already read the bytes (fast track, `*_any_status`).
    #[default]
    OnRead,
}

impl VersionVerification {
    /// True for the default; used by `skip_serializing_if`.
    pub fn is_on_read(&self) -> bool {
        matches!(self, VersionVerification::OnRead)
    }
}

impl AssetManagerOptions {
    /// Sets the dependency audit policy.
    pub fn with_dependency_audit(mut self, policy: DependencyAuditPolicy) -> Self {
        self.dependency_audit = policy;
        self
    }

    /// Sets the version verification policy.
    pub fn with_verify_versions(mut self, policy: VersionVerification) -> Self {
        self.verify_versions = policy;
        self
    }

    /// Sets the external change policy.
    pub fn with_external_change(mut self, policy: ExternalChangePolicy) -> Self {
        self.external_change = policy;
        self
    }

    /// Sets the job-queue capacity.
    pub fn with_job_capacity(mut self, capacity: usize) -> Self {
        self.job_capacity = Some(capacity);
        self
    }

    /// Sets the caching strategy of keyed assets whose recipe states none.
    pub fn with_recipe_cache_strategy(mut self, strategy: CacheStrategy) -> Self {
        self.recipe_cache_strategy = strategy;
        self
    }

    /// Sets the caching strategy of top-level non-keyed queries.
    pub fn with_query_cache_strategy(mut self, strategy: CacheStrategy) -> Self {
        self.query_cache_strategy = strategy;
        self
    }

    /// Sets whether predecessor boundaries are cut (`false`: never, for debugging).
    pub fn with_cut_predecessors(mut self, cut: bool) -> Self {
        self.cut_predecessors = Some(cut);
        self
    }

    /// Whether predecessor boundaries are cut; `true` unless set to `false`.
    pub fn cut_predecessors(&self) -> bool {
        self.cut_predecessors.unwrap_or(true)
    }

    /// Sets the stale-run policy's cancel time window (stored in whole milliseconds).
    pub fn with_stale_run_cancel_window(mut self, window: std::time::Duration) -> Self {
        self.stale_run_cancel_window_ms = Some(u64::try_from(window.as_millis()).unwrap_or(u64::MAX));
        self
    }

    /// The stale-run policy's cancel time window; ten seconds unless set.
    pub fn stale_run_cancel_window(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.stale_run_cancel_window_ms
                .unwrap_or(DEFAULT_STALE_RUN_CANCEL_WINDOW_MS),
        )
    }
}

/// Selects an asset-manager implementation without naming the environment it will serve.
///
/// A compile-time selector, deliberately **not** object-safe: it has a generic method and a
/// generic associated type, and is never used as `dyn`. See the module documentation for why the
/// manager type itself cannot be the parameter.
pub trait AssetManagerKind: 'static {
    /// The manager this kind produces for environment `E`.
    type Manager<E: Environment>: AssetManager<E>;

    /// Constructs the manager for an environment that already exists.
    ///
    /// Called from [`Environment::init_with_envref`], after the [`EnvRef`] is created and before
    /// anything else can observe it — so on both the builder path and the [`Environment::to_ref`]
    /// path. Synchronous: no store is touched, and the only work is in-memory.
    fn build<E: Environment>(
        envref: EnvRef<E>,
        options: &AssetManagerOptions,
    ) -> Result<Arc<Self::Manager<E>>, Error>;

    /// The recipe provider an environment of this kind installs when none is configured.
    ///
    /// This is on the *kind* rather than being a single global default because the kind is the
    /// only thing that distinguishes one built-in environment from another once they share
    /// [`GenericEnvironment`]. `SimpleEnvironment<V>` and `liquers_lib::DefaultEnvironment<V>`
    /// are otherwise the same type natively, and they have always disagreed here: the core
    /// environments resolve no recipes, while the library environment reads them through the
    /// store. Collapsing that would make every `-R/` query in an application relying on the
    /// library default fail with `KeyNotFound` — silently, since nothing stops compiling.
    ///
    /// Defaults to [`RecipeProviderChoice::Trivial`], which is the core behaviour; a kind
    /// overrides it only to carry a different crate's default.
    fn default_recipe_provider<E: Environment>() -> Arc<dyn AsyncRecipeProvider<E>> {
        RecipeProviderChoice::Trivial.provider()
    }

    /// The recipe providers an unconfigured [`EnvironmentBuilder`] resolves, as a configuration.
    ///
    /// Must describe the same chain as [`Self::default_recipe_provider`]; it exists so the builder
    /// can resolve the unconfigured case through [`crate::recipes::resolve_recipes`] like any
    /// other, which is what lets an appended entry see what is already there. Defaults to the
    /// empty chain, the core behaviour.
    fn unconfigured_recipes() -> RecipesConfig {
        RecipesConfig::Chain(Vec::new())
    }

    /// The list a configuration document without `recipes:` means
    /// ([`RecipesConfig::KindDefault`]). Defaults to `[recipes_yaml]`: a document that says nothing
    /// about recipes most plausibly wants them to work.
    fn default_recipes() -> Vec<RecipeProviderEntry> {
        vec![RecipeProviderEntry::named("recipes_yaml")]
    }

    /// The recipe provider entry types this kind knows. Defaults to `liquers-core`'s
    /// (`recipes_yaml`); a kind adds its crate's types, and a builder chains an integration's
    /// before them ([`EnvironmentBuilder::with_recipe_provider_factory`]).
    fn recipe_provider_factory<E: Environment>() -> ChainedRecipeProviderFactory<E> {
        ChainedRecipeProviderFactory::new().chain(Box::new(core_recipe_provider_factory()))
    }
}

/// The base of a builder's recipe provider chain: the last of the recipe setters wins.
enum RecipeBase<E: Environment> {
    /// Nothing configured: [`AssetManagerKind::unconfigured_recipes`].
    Unset,
    /// One provider supplied in code.
    Provider(Arc<dyn AsyncRecipeProvider<E>>),
    /// A configured list, resolved at build.
    Config(RecipesConfig),
}

/// A recipe provider added after the base, in call order.
enum AppendedRecipe<E: Environment> {
    /// Built from an entry; skipped when an entry of that name is already in the chain.
    Entry(RecipeProviderEntry),
    /// Supplied in code.
    Provider(Arc<dyn AsyncRecipeProvider<E>>),
}

/// Native queued execution: [`crate::assets::DefaultAssetManager`], with a job queue and an
/// expiration monitor.
///
/// Construction spawns two Tokio tasks, so this kind requires an active runtime — synchronous
/// construction does not mean runtime-free. Use [`Inline`] where that matters.
#[cfg(not(target_arch = "wasm32"))]
pub struct Queued;

#[cfg(not(target_arch = "wasm32"))]
impl AssetManagerKind for Queued {
    type Manager<E: Environment> = crate::assets::DefaultAssetManager<E>;

    fn build<E: Environment>(
        envref: EnvRef<E>,
        options: &AssetManagerOptions,
    ) -> Result<Arc<Self::Manager<E>>, Error> {
        let manager = match options.job_capacity {
            // A zero capacity is not "no limit", it is a deadlock: the job queue starts an asset
            // only while `running_count < capacity`, so with zero nothing ever starts and every
            // submitted evaluation parks forever. The caller gets a hang with no error, which is
            // strictly worse than a rejected configuration — and this is now reachable from a
            // configuration document, not just from a deliberate `with_capacity(0)`.
            Some(0) => {
                return Err(Error::general_error(
                    "job_capacity is 0; the queued asset manager would accept work and never run it. Use at least 1, or leave it unset for the default."
                        .to_string(),
                ))
            }
            Some(capacity) => crate::assets::DefaultAssetManager::with_capacity(envref, capacity),
            None => crate::assets::DefaultAssetManager::new(envref),
        };
        Ok(Arc::new(manager.with_policies(options)))
    }
}

/// Spawn-free inline execution: [`crate::assets::ImmediateAssetManager`].
///
/// Needs no Tokio runtime and starts no background task, which is what a browser requires. It is
/// the only kind available on wasm, and is also useful natively for deterministic tests.
pub struct Inline;

impl AssetManagerKind for Inline {
    type Manager<E: Environment> = crate::assets::ImmediateAssetManager<E>;

    fn build<E: Environment>(
        envref: EnvRef<E>,
        options: &AssetManagerOptions,
    ) -> Result<Arc<Self::Manager<E>>, Error> {
        if options.job_capacity.is_some() {
            return Err(Error::general_error(
                "job_capacity is set, but the inline asset manager has no job queue".to_string(),
            ));
        }
        Ok(Arc::new(
            crate::assets::ImmediateAssetManager::new(envref).with_policies(options),
        ))
    }
}

/// The kind used when none is named: [`Queued`] natively, [`Inline`] on wasm.
///
/// The default type parameter of both [`EnvironmentBuilder`] and [`GenericEnvironment`], so
/// `EnvironmentBuilder::<Value>::new()` is correct on every target.
#[cfg(not(target_arch = "wasm32"))]
pub type DefaultKind = Queued;
/// The kind used when none is named. On wasm only [`Inline`] exists.
#[cfg(target_arch = "wasm32")]
pub type DefaultKind = Inline;

/// Assembles and starts an [`Environment`].
///
/// The recommended way to construct an environment. Services are configured with the `with_*`
/// setters, commands are registered into the public [`Self::command_registry`] field, and
/// [`Self::build`] returns an [`EnvRef`] that is ready to evaluate — the manager is constructed,
/// installed and started before it returns.
///
/// The split between the setters and the registry field is not accidental: services can be
/// described by a configuration document, commands cannot (they are Rust functions, and no
/// document can name one). See [`crate::environment_config::EnvironmentConfig`].
///
/// ```ignore
/// let mut builder = EnvironmentBuilder::<Value>::new().with_async_store(store);
/// register_command!(&mut builder.command_registry, fn greet(state) -> result)?;
/// let envref = builder.build()?;
/// ```
pub struct EnvironmentBuilder<
    V: ValueInterface,
    P: PayloadType = (),
    K: AssetManagerKind = DefaultKind,
> {
    type_registry: TypeRegistry,
    async_store: Option<Arc<dyn AsyncStore>>,
    store_config: Option<(StoreRouterConfig, Box<dyn StoreFactory>, bool)>,
    /// Commands are registered here before [`Self::build`] freezes the environment.
    ///
    /// A public field rather than an accessor: `register_command!` needs a `&mut CommandRegistry`,
    /// which cannot be threaded through a by-value setter chain.
    pub command_registry: CommandRegistry<GenericEnvironment<V, P, K>>,
    recipe_base: RecipeBase<GenericEnvironment<V, P, K>>,
    /// Providers appended after the base, composed into one [`RecipeProviderChain`] by
    /// [`Self::build`]. See [`Self::with_appended_recipe_provider`].
    appended_recipes: Vec<AppendedRecipe<GenericEnvironment<V, P, K>>>,
    /// Entry-type factories chained before the kind's ([`Self::with_recipe_provider_factory`]).
    recipe_provider_factories: Vec<Box<dyn RecipeProviderFactory<GenericEnvironment<V, P, K>>>>,
    manager_options: AssetManagerOptions,
    /// Namespaces searched after any `ns`, replacing the registry's chain at [`Self::build`].
    /// `None` leaves the registry's `default_namespaces` as it is.
    default_namespaces: Option<Vec<String>>,
    validation_report: IssueReport,
    _payload: PhantomData<P>,
    _kind: PhantomData<K>,
}

impl<V: ValueInterface, P: PayloadType, K: AssetManagerKind> Default
    for EnvironmentBuilder<V, P, K>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<V: ValueInterface, P: PayloadType, K: AssetManagerKind> EnvironmentBuilder<V, P, K> {
    /// A builder with a type registry from `V`, no store, and no recipe provider.
    ///
    /// The unconfigured recipe provider resolves to [`AssetManagerKind::default_recipe_provider`],
    /// which is [`RecipeProviderChoice::Trivial`] for the core kinds. That is deliberately not the
    /// same as the *document* default — see [`RecipeProviderChoice`] — nor the same as
    /// `liquers-lib`'s kind, which reads recipes through the store.
    pub fn new() -> Self {
        EnvironmentBuilder {
            type_registry: TypeRegistry::from_value_type::<V>(),
            async_store: None,
            store_config: None,
            command_registry: CommandRegistry::new(),
            recipe_base: RecipeBase::Unset,
            appended_recipes: Vec::new(),
            recipe_provider_factories: Vec::new(),
            manager_options: AssetManagerOptions::default(),
            default_namespaces: None,
            validation_report: IssueReport::default(),
            _payload: PhantomData,
            _kind: PhantomData,
        }
    }

    /// Supplies a type registry, for an integration adding a type `V` cannot describe statically.
    ///
    /// **Extend** [`TypeRegistry::from_value_type`]: starting from [`TypeRegistry::new`] loses
    /// every type the build already had, including the `error` pseudo-type that even a failed
    /// asset needs.
    pub fn with_type_registry(mut self, registry: TypeRegistry) -> Self {
        self.type_registry = registry;
        self
    }

    /// Supplies an already-constructed asynchronous store.
    pub fn with_async_store(mut self, store: Arc<dyn AsyncStore>) -> Self {
        self.async_store = Some(store);
        self
    }

    /// Builds the store from a configuration document and a factory chain.
    ///
    /// Construction is deferred to [`Self::build`], which is what keeps this setter infallible and
    /// chainable; a malformed configuration, an unset `${VAR}` reference or a store type no
    /// factory claims surfaces there.
    pub fn with_store_config(
        mut self,
        config: StoreRouterConfig,
        factory: Box<dyn StoreFactory>,
    ) -> Self {
        self.store_config = Some((config, factory, true));
        self
    }

    /// [`Self::with_store_config`] without `${VAR}` expansion.
    ///
    /// For an environment that has none — a browser page — or where expansion was already done.
    /// Mirrors [`StoreRouterBuilder::build_without_env_expansion`].
    pub fn with_store_config_unexpanded(
        mut self,
        config: StoreRouterConfig,
        factory: Box<dyn StoreFactory>,
    ) -> Self {
        self.store_config = Some((config, factory, false));
        self
    }

    /// Supplies a recipe provider as the whole base of the chain.
    ///
    /// The last of [`Self::with_recipe_provider`], [`Self::with_recipe_provider_choice`] and
    /// [`Self::with_recipes`] wins; appended providers are kept.
    pub fn with_recipe_provider(
        mut self,
        provider: Arc<dyn AsyncRecipeProvider<GenericEnvironment<V, P, K>>>,
    ) -> Self {
        self.recipe_base = RecipeBase::Provider(provider);
        self
    }

    /// Selects the recipe providers by keyword: [`RecipeProviderChoice::Default`] is the kind's
    /// default list ([`AssetManagerKind::default_recipes`]), [`RecipeProviderChoice::Trivial`] the
    /// empty chain. The same as [`Self::with_recipes`] with the keyword's [`RecipesConfig`].
    pub fn with_recipe_provider_choice(self, choice: RecipeProviderChoice) -> Self {
        self.with_recipes(choice.into())
    }

    /// Configures the recipe provider chain as a list of entries, as a document's `recipes:` does.
    ///
    /// Resolution is deferred to [`Self::build`], so an unknown or unavailable entry type
    /// surfaces there (`specs/design/recipe-provider-chain-config/`).
    pub fn with_recipes(mut self, recipes: RecipesConfig) -> Self {
        self.recipe_base = RecipeBase::Config(recipes);
        self
    }

    /// Adds recipe provider entry types, consulted **before** the kind's own
    /// ([`AssetManagerKind::recipe_provider_factory`]), so an integration may override a name, as
    /// store factories can. Factories added later are consulted before earlier ones.
    pub fn with_recipe_provider_factory(
        mut self,
        factory: Box<dyn RecipeProviderFactory<GenericEnvironment<V, P, K>>>,
    ) -> Self {
        self.recipe_provider_factories.push(factory);
        self
    }

    /// Appends an entry after the base, unless an entry of that name is already in the chain.
    ///
    /// The idempotent way for a crate to add its provider: `liquers-lib`'s
    /// `with_records_recipe_provider` appends `manifest` this way, so it cannot add a second
    /// manifest provider to a default that already holds one.
    pub fn with_appended_recipe_entry(mut self, entry: RecipeProviderEntry) -> Self {
        self.appended_recipes.push(AppendedRecipe::Entry(entry));
        self
    }

    /// Appends a provider consulted after the base and everything appended before it.
    ///
    /// [`Self::build`] composes one [`RecipeProviderChain`] of the base, then the appended entries
    /// and providers in call order. Every member of a chain is asked for every key, so a provider
    /// appended here that serves keys a base member also serves makes those keys a configuration
    /// error: appending a second `ManifestRecipeProvider` after a default that already holds
    /// `manifest`, for example. Prefer [`Self::with_appended_recipe_entry`] for a provider that
    /// has an entry type.
    pub fn with_appended_recipe_provider(
        mut self,
        provider: Arc<dyn AsyncRecipeProvider<GenericEnvironment<V, P, K>>>,
    ) -> Self {
        self.appended_recipes
            .push(AppendedRecipe::Provider(provider));
        self
    }

    /// The factory chain this builder resolves entries through: its own factories, latest first,
    /// then the kind's.
    fn resolved_recipe_provider_factory(
        factories: Vec<Box<dyn RecipeProviderFactory<GenericEnvironment<V, P, K>>>>,
    ) -> ChainedRecipeProviderFactory<GenericEnvironment<V, P, K>> {
        let mut chained = K::recipe_provider_factory::<GenericEnvironment<V, P, K>>();
        for factory in factories {
            chained = chained.chain_first(factory);
        }
        chained
    }

    /// Resolves the recipe base and the appended providers into the environment's chain.
    fn build_recipe_chain(
        recipe_base: RecipeBase<GenericEnvironment<V, P, K>>,
        appended: Vec<AppendedRecipe<GenericEnvironment<V, P, K>>>,
        factories: Vec<Box<dyn RecipeProviderFactory<GenericEnvironment<V, P, K>>>>,
    ) -> Result<RecipeProviderChain<GenericEnvironment<V, P, K>>, Error> {
        let factory = Self::resolved_recipe_provider_factory(factories);
        let default_list = K::default_recipes();
        let mut chain = match recipe_base {
            RecipeBase::Unset => crate::recipes::resolve_recipes(
                &K::unconfigured_recipes(),
                &default_list,
                &factory,
            )?,
            RecipeBase::Config(recipes) => {
                crate::recipes::resolve_recipes(&recipes, &default_list, &factory)?
            }
            RecipeBase::Provider(provider) => {
                RecipeProviderChain::named(vec![("provider".to_string(), provider)])
            }
        };
        let mut names = chain.names();
        for item in appended {
            match item {
                AppendedRecipe::Entry(entry) => {
                    // An entry of type `default` splices the kind's list, as in a document.
                    let expanded =
                        expand_recipes(&RecipesConfig::Chain(vec![entry]), &default_list)?;
                    for entry in expanded {
                        // Skipped when any member has its type: an appended entry is idempotent
                        // (`with_records_recipe_provider` appends a bare `manifest`), so a repeated
                        // type comes from a document only. A repeated member is `type#position`.
                        if has_member_of_type(&names, &entry.provider_type) {
                            continue;
                        }
                        let provider = factory.create(&entry)?;
                        names.push(entry.provider_type.clone());
                        chain.push_named(entry.provider_type, provider);
                    }
                }
                AppendedRecipe::Provider(provider) => {
                    let name = format!("#{}", names.len());
                    names.push(name.clone());
                    chain.push_named(name, provider);
                }
            }
        }
        Ok(chain)
    }

    /// Supplies per-manager construction settings.
    pub fn with_asset_manager_options(mut self, options: AssetManagerOptions) -> Self {
        self.manager_options = options;
        self
    }

    /// Namespaces a query searches after those of its last `ns`, highest priority first.
    ///
    /// At [`Self::build`] they replace the registry's `default_namespaces`, with root appended
    /// unless the list names it (`[pl]` searches `pl`, then root). An empty list means root only.
    /// Applied by `default_namespaces:` in a configuration document. See
    /// `specs/design/plan-default-namespaces/`.
    pub fn with_default_namespaces<S: Into<String>>(
        mut self,
        namespaces: impl IntoIterator<Item = S>,
    ) -> Self {
        self.default_namespaces = Some(namespaces.into_iter().map(Into::into).collect());
        self
    }

    /// Writes the configured default namespaces into the registry. An empty entry is refused: root
    /// is written `root`, so an empty string is a mistake such as a trailing separator.
    ///
    /// Idempotent and non-consuming, so [`Self::validate`] and [`Self::build`] both see the chain
    /// the environment will have.
    fn apply_default_namespaces(&mut self) -> Result<(), Error> {
        let Some(configured) = self.default_namespaces.as_ref() else {
            return Ok(());
        };
        if configured.iter().any(|ns| ns.is_empty()) {
            return Err(Error::configuration_error(format!(
                "default_namespaces {configured:?} contains an empty entry; write the root namespace as 'root'"
            )));
        }
        self.command_registry.command_metadata_registry.default_namespaces =
            crate::command_metadata::CommandMetadataRegistry::default_namespace_chain(configured);
        Ok(())
    }

    /// Rebuilds and returns diagnostics for the configuration currently held by this builder.
    pub fn validate(&mut self) -> &IssueReport {
        let namespaces = self.apply_default_namespaces();
        self.validation_report = self.command_registry.command_metadata_registry.check();
        if let Err(error) = namespaces {
            self.validation_report.extend([crate::issue_report::Issue::generic(
                crate::issue_report::IssueSeverity::Error,
                error.message.clone(),
            )]);
        }
        &self.validation_report
    }

    /// The report produced by the latest [`Self::validate`] call, initially empty.
    pub fn validation_report(&self) -> &IssueReport {
        &self.validation_report
    }

    /// Constructs the environment, installs and starts its asset manager, and shares it.
    ///
    /// The returned reference is ready to evaluate: command metadata versions have been refreshed
    /// and registered into the dependency manager before it is handed back. Delegates to
    /// [`Environment::try_to_ref`] rather than reimplementing that sequence.
    pub fn build(mut self) -> Result<EnvRef<GenericEnvironment<V, P, K>>, Error> {
        self.apply_default_namespaces()?;
        let validation_report = self.validate().clone();
        if !validation_report.is_empty() {
            validation_report.emit();
        }
        if let Some(error) = validation_report.to_error("Command metadata registry") {
            return Err(error);
        }
        let async_store: Arc<dyn AsyncStore> =
            match (self.async_store, self.store_config) {
                (Some(store), None) => store,
                (None, Some((config, factory, expand))) => {
                    // Metadata sections compile against this environment's own registry, so a
                    // `store_config` entry registered by a library is available to them.
                    let builder = StoreRouterBuilder::new(config, factory).with_store_config(
                        self.command_registry.command_metadata_registry.clone(),
                        self.command_registry.store_config.clone(),
                    );
                    if expand {
                        builder.build_store()?
                    } else {
                        builder.build_store_without_env_expansion()?
                    }
                }
                (Some(_), Some(_)) => return Err(Error::general_error(
                    "both a store and a store configuration were supplied; use one or the other"
                        .to_string(),
                )),
                (None, None) => Arc::new(crate::store::NoAsyncStore),
            };

        // Every environment holds a chain (`specs/design/recipe-provider-chain-config/`).
        let recipe_provider: Arc<dyn AsyncRecipeProvider<GenericEnvironment<V, P, K>>> =
            Arc::new(Self::build_recipe_chain(
                self.recipe_base,
                self.appended_recipes,
                self.recipe_provider_factories,
            )?);

        let environment = GenericEnvironment::assemble(
            self.type_registry,
            async_store,
            self.command_registry,
            recipe_provider,
            self.manager_options,
        );
        environment.try_to_ref()
    }
}

/// Whether a chain whose members are `names` has a member of `provider_type`. A member is named by
/// its type, or `type#position` when its type repeats; a provider supplied in code is `#position`.
fn has_member_of_type(names: &[String], provider_type: &str) -> bool {
    names
        .iter()
        .any(|name| name.split('#').next() == Some(provider_type))
}

#[cfg(test)]
mod tests {

    /// liquers-py-recipes AC-12: an appended entry is skipped when any member has its type, a
    /// repeated (`type#position`) member included, so `with_records_recipe_provider` stays
    /// idempotent when a document repeats a type.
    #[test]
    fn an_appended_entry_is_skipped_when_its_type_is_listed() {
        let names: Vec<String> = ["recipes_yaml", "convert#1", "convert#2", "#3"]
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert!(super::has_member_of_type(&names, "recipes_yaml"));
        assert!(super::has_member_of_type(&names, "convert"));
        assert!(!super::has_member_of_type(&names, "manifest"));
        assert!(!super::has_member_of_type(&names, "conv"));
    }

    /// plan-policy: `AssetManagerOptions` derives `Default`, so the cut switch must still default
    /// to "cut" — the trap a plain `bool` field would fall into.
    #[test]
    fn default_options_cut_predecessors() {
        let options = AssetManagerOptions::default();
        assert!(options.cut_predecessors());
        assert_eq!(options.cut_predecessors, None);
        assert!(!options.clone().with_cut_predecessors(false).cut_predecessors());
        assert_eq!(options.recipe_cache_strategy, CacheStrategy::All);
        assert_eq!(options.query_cache_strategy, CacheStrategy::All);
    }

    use super::*;
    use crate::command_metadata::{CommandKey, CommandMetadata};
    use crate::metadata::DependencyKey;
    use crate::value::Value;

    #[test]
    fn validation_report_is_available_before_build() {
        let mut builder = EnvironmentBuilder::<Value, (), Inline>::new();
        let mut metadata = CommandMetadata::new("invalid");
        let mut multiple = crate::command_metadata::ArgumentInfo::argument("values");
        multiple.multiple = true;
        metadata.arguments.push(multiple);
        metadata
            .arguments
            .push(crate::command_metadata::ArgumentInfo::argument("tail"));
        builder
            .command_registry
            .command_metadata_registry
            .add_command(&metadata);

        assert!(builder.validate().has_errors());
        assert_eq!(builder.validation_report().error_count(), 1);
        assert!(builder.build().is_err());
    }

    /// Registers one command so startup has a version to register.
    fn probe(builder: &mut EnvironmentBuilder<Value>) -> CommandKey {
        let key = CommandKey::new_name("probe");
        builder
            .command_registry
            .command_metadata_registry
            .add_command(&CommandMetadata::new("probe"));
        key
    }

    /// T1 (version half): the command's metadata version is in the dependency manager the instant
    /// `build()` returns.
    ///
    /// Before this work the same assertion after `to_ref()` found `None`: startup was a detached
    /// task. That is the whole defect, and this is the inverted reproduction of it — no sleep, no
    /// yield.
    #[tokio::test]
    async fn command_version_present_immediately_after_build() {
        let mut builder = EnvironmentBuilder::<Value>::new();
        let key = probe(&mut builder);

        let envref = builder.build().expect("build");

        let dep_key = DependencyKey::for_command_metadata(&key);
        assert!(
            envref
                .get_asset_manager()
                .dependency_manager()
                .get_version(&dep_key)
                .await
                .is_some(),
            "the metadata version must be registered before build() returns"
        );
        let impl_key = DependencyKey::for_command_implementation(&key);
        let _ = impl_key;
    }

    /// T13 (graph half): the version that reaches the dependency graph is the **refreshed** one.
    ///
    /// `register_command!` mutates metadata after the registry computes `metadata_version`. If the
    /// refresh did not precede startup, the graph would hold a version no command ever had, and
    /// every later comparison against it would be wrong — silently, since nothing errors.
    #[tokio::test]
    async fn build_registers_the_refreshed_metadata_version() {
        let mut builder = EnvironmentBuilder::<Value>::new();
        let key = probe(&mut builder);

        let cmr = &mut builder.command_registry.command_metadata_registry;
        let stale = cmr.get(key.clone()).unwrap().metadata_version;
        cmr.get_mut(key.clone())
            .unwrap()
            .with_doc("changed after the initial metadata version was calculated");

        let envref = builder.build().expect("build");

        let refreshed = envref
            .get_command_metadata_registry()
            .get(key.clone())
            .unwrap()
            .metadata_version;
        assert_ne!(refreshed, stale, "the refresh must recompute the version");

        let registered = envref
            .get_asset_manager()
            .dependency_manager()
            .get_version(&DependencyKey::for_command_metadata(&key))
            .await
            .expect("a version must be registered");
        assert_eq!(
            registered, refreshed,
            "the dependency graph must hold the refreshed version, not the stale one"
        );
    }

    /// T8: refreshing when nothing changed reports no work, however often it runs.
    #[tokio::test]
    async fn refresh_reports_nothing_when_nothing_changed() {
        let mut builder = EnvironmentBuilder::<Value>::new();
        probe(&mut builder);
        let envref = builder.build().expect("build");
        let manager = envref.get_asset_manager();

        assert!(manager
            .refresh_command_versions()
            .expect("refresh")
            .is_empty());
        assert!(manager
            .refresh_command_versions()
            .expect("refresh")
            .is_empty());
    }

    /// T7: a changed metadata version *is* reported by a refresh, which is what makes the barrier
    /// re-runnable rather than one-shot.
    ///
    /// This is the mechanism `POST-INIT-COMMAND-REGISTRATION` needs: the reported keys are exactly
    /// those whose dependents must be expired, and `refresh_command_versions_and_expire` applies
    /// the cascade for them.
    #[tokio::test]
    async fn refresh_reports_a_changed_version() {
        let mut builder = EnvironmentBuilder::<Value>::new();
        let key = probe(&mut builder);
        let envref = builder.build().expect("build");

        // Nothing changed yet.
        let manager = envref.get_asset_manager();
        assert!(manager
            .refresh_command_versions()
            .expect("refresh")
            .is_empty());

        // Register a *different* version for the same key, simulating a metadata edit that a
        // future dynamic-registration path would make.
        let dep_key = DependencyKey::for_command_metadata(&key);
        let bumped = crate::metadata::Version::new(9_999);
        let changed = manager
            .dependency_manager()
            .register_version_sync(&dep_key, bumped);
        assert!(
            changed,
            "overwriting an occupied entry with a different version must report the change"
        );

        // The next refresh puts the real version back, and reports that as a change.
        let reported = manager.refresh_command_versions().expect("refresh");
        assert!(
            reported.contains(&dep_key),
            "a version that differs from the registry's must be reported, got {reported:?}"
        );
    }

    /// T2 — **the original bug**, as a direct assertion.
    ///
    /// `AssetManager::register_plan_dependencies` reads a known version for each plan dependency.
    /// When startup had not run, that read returned `None`, the registration skipped, and the plan's
    /// dependency edges were **silently** not registered — no error, no log, just a dependency
    /// graph that would never invalidate anything. That is `QUEUED-MANAGER-STARTUP-READINESS`, and
    /// this asserts the inverse: an edge registered against a command key immediately after
    /// construction, with nothing awaited in between.
    #[tokio::test]
    async fn plan_dependencies_registered_immediately_after_build() {
        use crate::dependencies::{DependencyRelation, PlanDependency};

        let mut builder = EnvironmentBuilder::<Value>::new();
        let key = probe(&mut builder);
        let envref = builder.build().expect("build");
        let manager = envref.get_asset_manager();

        let command_key = DependencyKey::for_command_metadata(&key);
        let dependent = crate::parse::parse_key("report.txt").expect("key");

        manager
            .register_plan_dependencies(
                &dependent,
                &[PlanDependency::new(
                    command_key.clone(),
                    DependencyRelation::StateArgument,
                )],
            )
            .await
            .expect("register");

        // Expiring the command must now reach the dependent. Before this work the edge was never
        // created, so this returned nothing at all.
        let expired = manager.dependency_manager().expire(&command_key).await;
        let dependent_dep_key = DependencyKey::from(&dependent);
        assert!(
            expired.contains_key(&dependent_dep_key),
            "expiring the command must cascade to the asset that depends on it; got {:?}",
            expired.keys
        );
    }

    /// The other half of T2: a dependency key with no registered version.
    ///
    /// `register_plan_dependencies` used to skip such a key silently, so no edge formed. Before the
    /// startup guarantee *every* command key was in that state during the startup window. It now
    /// adds the edge with `Version::unknown()` (dependency-audit-and-expiry-provenance, Step 8),
    /// so the dependent is reachable by whatever registers a version later — a folder listing, in
    /// practice — and expires on it.
    #[tokio::test]
    async fn an_unregistered_dependency_version_registers_an_unknown_edge() {
        use crate::dependencies::{DependencyRelation, PlanDependency};

        let mut builder = EnvironmentBuilder::<Value>::new();
        probe(&mut builder);
        let envref = builder.build().expect("build");
        let manager = envref.get_asset_manager();

        // A command that was never registered, so startup never gave it a version.
        let unknown = DependencyKey::for_command_metadata(&CommandKey::new_name("never_declared"));
        let dependent = crate::parse::parse_key("report.txt").expect("key");

        manager
            .register_plan_dependencies(
                &dependent,
                &[PlanDependency::new(
                    unknown.clone(),
                    DependencyRelation::StateArgument,
                )],
            )
            .await
            .expect("register");

        // `expire` reports the key itself alongside its dependents, so the assertion is about the
        // dependent: it is present, because the edge was created with an unknown version.
        let expired = manager.dependency_manager().expire(&unknown).await;
        let dependent_dep_key = DependencyKey::from(&dependent);
        assert!(
            expired.contains_key(&dependent_dep_key),
            "the edge exists although no version was registered; got {:?}",
            expired.keys
        );
    }

    /// A zero job capacity is rejected rather than accepted into a deadlock.
    ///
    /// `JobQueue` starts an asset only while `running_count < capacity`, so capacity zero accepts
    /// every submission and runs none of them: the caller waits forever with no error. Since
    /// `job_capacity` is now reachable from a configuration document, that has to fail at build
    /// time — a hang is the one outcome a misconfiguration must not produce.
    #[tokio::test]
    async fn a_zero_job_capacity_is_rejected() {
        let result = EnvironmentBuilder::<Value>::new()
            .with_asset_manager_options(AssetManagerOptions::default().with_job_capacity(0))
            .build();

        match result {
            Ok(_) => panic!("job_capacity 0 would accept work and never run it"),
            Err(e) => {
                let message = e.to_string();
                assert!(
                    message.contains("job_capacity"),
                    "the error must name the offending option, got: {message}"
                );
            }
        }
    }

    /// A capacity of one is the smallest workable value and is accepted.
    #[tokio::test]
    async fn a_job_capacity_of_one_is_accepted() {
        let envref = EnvironmentBuilder::<Value>::new()
            .with_asset_manager_options(AssetManagerOptions::default().with_job_capacity(1))
            .build()
            .expect("capacity 1 is valid");
        assert!(envref.get_asset_manager().is_started());
    }

    /// The two per-crate recipe-provider defaults are distinct, and both are expressible as a
    /// `RecipeProviderChoice`.
    ///
    /// `liquers-core` defaults to `Trivial`; `liquers-lib`'s `default_environment_builder`
    /// configures `Default`. Collapsing them would silently stop `-R/` queries resolving for every
    /// application that relied on the library default, with no compile error anywhere.
    #[test]
    fn core_builder_defaults_to_the_trivial_provider() {
        let builder = EnvironmentBuilder::<Value, (), Inline>::new();
        assert!(
            matches!(builder.recipe_base, RecipeBase::Unset),
            "an unconfigured builder holds no provider; build() resolves the empty chain"
        );
        assert_eq!(
            Inline::unconfigured_recipes(),
            RecipesConfig::Chain(Vec::new())
        );

        let configured = EnvironmentBuilder::<Value, (), Inline>::new()
            .with_recipe_provider_choice(RecipeProviderChoice::Default);
        assert!(matches!(
            configured.recipe_base,
            RecipeBase::Config(RecipesConfig::KindDefault)
        ));
    }

    /// A store and a store configuration are mutually exclusive, and saying both is an error
    /// rather than a silent precedence rule.
    #[test]
    fn a_store_and_a_store_config_conflict() {
        let result = EnvironmentBuilder::<Value, (), Inline>::new()
            .with_async_store(Arc::new(crate::store::NoAsyncStore))
            .with_store_config(
                StoreRouterConfig::new(),
                Box::new(crate::store_factory::default_store_factory()),
            )
            .build();
        match result {
            Ok(_) => panic!("configuring both a store and a store configuration must fail"),
            Err(e) => assert!(e.to_string().contains("store configuration")),
        }
    }
    #[test]
    fn audit_policy_defaults_to_explicit_and_round_trips() {
        assert_eq!(DependencyAuditPolicy::default(), DependencyAuditPolicy::Explicit);
        assert!(DependencyAuditPolicy::Explicit.is_explicit());
        assert!(!DependencyAuditPolicy::OnLoad.is_explicit());
        assert_eq!(AssetManagerOptions::default().dependency_audit, DependencyAuditPolicy::Explicit);
        for policy in [DependencyAuditPolicy::Explicit, DependencyAuditPolicy::OnLoad] {
            let yaml = serde_yaml::to_string(&policy).expect("serialize");
            let back: DependencyAuditPolicy = serde_yaml::from_str(&yaml).expect("parse");
            assert_eq!(back, policy);
        }
        let on_load: DependencyAuditPolicy = serde_yaml::from_str("on_load").expect("snake_case");
        assert_eq!(on_load, DependencyAuditPolicy::OnLoad);
    }

    #[test]
    fn options_omit_defaults_in_yaml() {
        let yaml = serde_yaml::to_string(&AssetManagerOptions::default()).expect("serialize");
        assert!(!yaml.contains("dependency_audit"), "{yaml}");
        assert!(!yaml.contains("verify_versions"), "{yaml}");
        assert!(!yaml.contains("external_change"), "{yaml}");
        let parsed: AssetManagerOptions = serde_yaml::from_str("{}").expect("empty parses");
        assert_eq!(parsed, AssetManagerOptions::default());
    }

    #[test]
    fn options_write_non_defaults() {
        let options = AssetManagerOptions::default()
            .with_dependency_audit(DependencyAuditPolicy::OnLoad)
            .with_verify_versions(VersionVerification::Off)
            .with_external_change(ExternalChangePolicy::Corrupted);
        let yaml = serde_yaml::to_string(&options).expect("serialize");
        assert!(yaml.contains("dependency_audit: on_load"), "{yaml}");
        assert!(yaml.contains("verify_versions: off"), "{yaml}");
        assert!(yaml.contains("external_change: corrupted"), "{yaml}");
        let back: AssetManagerOptions = serde_yaml::from_str(&yaml).expect("parse");
        assert_eq!(back, options);
    }

    /// AC-8 of `cancel-superseded-evaluations`: ten seconds when absent, `0` accepted, and the
    /// field round-trips through the `assets:` YAML (absent when unset).
    #[test]
    fn stale_run_cancel_window_default_and_yaml() {
        let default = AssetManagerOptions::default();
        assert_eq!(default.stale_run_cancel_window(), std::time::Duration::from_secs(10));
        let yaml = serde_yaml::to_string(&default).expect("serialize");
        assert!(!yaml.contains("stale_run_cancel_window_ms"), "{yaml}");

        let zero: AssetManagerOptions =
            serde_yaml::from_str("stale_run_cancel_window_ms: 0").expect("deserialize");
        assert_eq!(zero.stale_run_cancel_window(), std::time::Duration::ZERO);
        let yaml = serde_yaml::to_string(&zero).expect("serialize");
        assert!(yaml.contains("stale_run_cancel_window_ms: 0"), "{yaml}");

        let set = AssetManagerOptions::default()
            .with_stale_run_cancel_window(std::time::Duration::from_millis(2500));
        assert_eq!(set.stale_run_cancel_window_ms, Some(2500));
    }

    #[test]
    fn with_dependency_audit_sets_policy() {
        let options = AssetManagerOptions::default().with_dependency_audit(DependencyAuditPolicy::OnLoad);
        assert_eq!(options.dependency_audit, DependencyAuditPolicy::OnLoad);
    }

    #[test]
    fn with_verify_versions_sets_policy() {
        assert_eq!(AssetManagerOptions::default().verify_versions, VersionVerification::OnRead);
        let options = AssetManagerOptions::default().with_verify_versions(VersionVerification::Off);
        assert_eq!(options.verify_versions, VersionVerification::Off);
    }

    #[test]
    fn with_external_change_sets_policy() {
        assert_eq!(AssetManagerOptions::default().external_change, ExternalChangePolicy::UserInput);
        let options = AssetManagerOptions::default().with_external_change(ExternalChangePolicy::Corrupted);
        assert_eq!(options.external_change, ExternalChangePolicy::Corrupted);
    }

}
