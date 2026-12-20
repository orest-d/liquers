//! Recipe definitions and recipe-provider lookup.
//!
//! # Purpose
//!
//! A [`Recipe`] augments a query in multiple ways:
//! - It allows to specify additional human facing data such as title and description, which would be difficult in a compact query string.
//! - Recipes can specify whether the asset is volatile or when it expires.
//! - Recipes can place the query in a logical hierarchical structure similar to a filesystem.
//!   This allows to organize queries, give them names, lazily execute them, cache the results (via AssetManager) and access the results similarly as files.
//! - Recipes can override query parameters and pass this way more complex arguments to the query, e.g. longer texts or strings.
//! - Recipes can be used internally to represent complex asset queries, e.g. to implement web APIs with arguments specified in JSON format.
//!
//! Converting a recipe with [`Recipe::to_plan`] builds a [`Plan`] but does not execute it.
//! Recipe conversion is only the synchronous planning phase. Environment-backed dependency
//! volatility and expiration are incorporated later by interpreter finalization before execution.
//!
//! # Main components
//!
//! - [`Recipe`]: one query or pipeline with its title, description, overrides and caching
//!   settings. [`Recipe::is_source_declaration`] tells a *source recipe* — a query that is only a
//!   filename — which declares stored data instead of computing it; a `.node` filename alone
//!   (`1.node`) is an empty node instead.
//! - [`RecipeList`]: the recipes of a folder, as read from `recipes.yaml`, with the optional
//!   `tree:` section ([`crate::recipe_tree::TreeDeclaration`]).
//! - [`AsyncRecipeProvider`]: resolves recipes registered for logical keys — what recipes are
//!   available in each directory. [`DefaultRecipeProvider`] reads `<directory>/recipes.yaml`;
//!   filenames derived from recipe queries identify the assets in that directory. A folder whose
//!   recipe tree fails its check is served as plain recipes, not refused: the check describes a
//!   folder and never blocks it (design `strict-tree-editing`). A recipe
//!   looked up by key must use [`Recipe::to_plan_for_key`], because keyed assets are globally
//!   shared and cannot receive a per-evaluation payload.
//! - [`RecipesConfig`], [`RecipeProviderFactory`] and [`RecipeProviderChain`]: recipe providers
//!   configured by name and chained; custom providers can supply recipes from other sources.
//!
//! # Where it is used
//!
//! The asset manager (`crate::assets`) asks the environment's provider for a key's recipe and
//! evaluates it; `liquers-validate --recipes` plans every recipe of a file; the editors of
//! `liquers-lib` edit a recipe's query in place.
//!
//! # Related concepts
//!
//! [`crate::plan`] (the plan a recipe becomes), [`crate::recipe_tree`] (a folder's recipes as a
//! checked tree), `specs/reference/RECIPES_AND_PLANS.md` and `specs/reference/RECIPE_TREES.md`.
//! The `recipes.yaml` files are meant to be human-readable and editable and are typically written
//! by hand, specifying what needs to be calculated and how.
//!
//! # Examples
//!
//! ```
//! # use liquers_core::recipes::RecipeList;
//! let list: RecipeList = serde_yaml::from_str(r#"
//! recipes:
//!   - {query: tyre.txt, title: Tyre}
//!   - {query: "-R/./tyre.txt/-/wheel.txt", title: Wheel}
//! "#).unwrap();
//! assert!(list.recipes[0].is_source_declaration());
//! assert!(!list.recipes[1].is_source_declaration());
//! assert!(list.tree.is_none());
//! ```

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{
    cache_strategy::CacheStrategy,
    command_metadata::{
        ArgumentInfo, ArgumentType, CommandMetadata, CommandMetadataRegistry, CommandParameterValue,
        VariadicShape,
    },
    context::{EnvRef, Environment},
    error::{Error, ErrorType},
    expiration::Expires,
    metadata::{AssetInfo, Status},
    parse::{parse_key, parse_query},
    plan::{analyze_plan_dependencies, ParameterValue, Plan, Step, VolatilitySource},
    query::{Key, Position, Query, ResourceName},
};

/// Declarative instructions and metadata for producing an asset.
///
/// [`Recipe::new`] validates and canonicalizes query text. Public fields and Serde
/// deserialization intentionally do not validate eagerly, so methods that parse `query`, `cwd`,
/// or links remain fallible.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Recipe {
    /// Encoded query compiled into a plan.
    /// Note: query can be invalid - e.g. because it is unfinished or by user mistake.
    /// Since queries may often contain such mistakes,
    /// it is important that an invalid query does not invalidate other valid recipes.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub query: String,

    /// A pipeline that runs before `query`, which continues from its state; alone, it is the
    /// whole recipe (`specs/reference/PIPELINES.md`). It takes literal values only: a
    /// placeholder is a planning error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<crate::pipeline::Pipeline>,
    /// Human-facing recipe title.
    /// The size is not enforced, but this should ideally be a short string, preferably a single line
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub title: String,
    /// Human-facing recipe description.
    /// This should ideally be a short and concise description/documentation of the asset.
    /// The recommended size is be multiple lines - a paragraph or two.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub description: String,
    /// JSON-value overrides indexed by command parameter name.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    #[serde(default)]
    pub arguments: HashMap<String, Value>,
    /// Encoded query-link overrides indexed by command parameter name.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    #[serde(default)]
    pub links: HashMap<String, String>,
    /// Logical working key used to resolve relative keys and links.
    /// This should not be specified in recipes.yaml - it is set by the recipe provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    pub cwd: Option<String>,
    /// Marks the whole plan volatile, in addition to volatility inferred from it.
    ///
    /// A volatile recipe is volatile **from its first action**, not merely in its result:
    /// nothing in it is cached, and no predecessor boundary is cut out of it. A boundary is a
    /// cache entry, and a plan declared volatile is one whose intermediates must not be cached.
    ///
    /// The alternative reading — volatility applying only to the last action — produces an asset
    /// that is dutifully recomputed and restores the same cached prefix every time: volatile in
    /// name, fixed in value. Measured before this rule existed, the prefix of such a recipe ran
    /// once across two evaluations instead of twice.
    ///
    /// This flag carries no position, so it cannot mark *where* a non-volatile part of a plan
    /// ends. The positional instrument is the `v` instruction. Use `volatile: true` to say
    /// *this recipe is volatile*, which is the case it exists for: covering impurity a command
    /// did not declare.
    ///
    /// Recorded on the plan as [`crate::plan::VolatilitySource::Declared`].
    #[serde(skip_serializing_if = "is_false")]
    #[serde(default = "false_default")]
    pub volatile: bool,
    /// Provider-supplied indication that validation found a circular dependency.
    /// This serves as an early warning that the recipe may not be valid.
    /// `Recipe::to_plan` does not recompute or enforce this field.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_circular_dependencies: bool,
    /// Key reported by the provider when `has_circular_dependencies` is true.
    /// This is used to identify the circular dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circular_dependency_key: Option<Key>,
    /// Recipe-level expiration, combined into the plan's own expiration by [`Self::to_plan`].
    ///
    /// This bounds how long the resulting asset stays valid. It says nothing about the purity of
    /// the computation, so — unlike [`Self::volatile`] — a finite expiration does **not** stop a
    /// predecessor boundary being cut: a pure prefix behind it is still soundly cached, and its
    /// own expiration comes from its own dependencies.
    ///
    /// An expiration that is itself volatile (`Expires::Immediately`, or a combination
    /// containing one) is the exception, and contributes
    /// [`crate::plan::VolatilitySource::Declared`] like `volatile: true`.
    #[serde(default, skip_serializing_if = "Expires::is_never")]
    pub expires: Expires,

    /// When present, controls whether the produced value is written to the store.
    ///
    /// `None` (the default) means `true` — the produced value is written. `Some(false)` means the
    /// value is not written, and no metadata-only entry is left either. An existing stored copy is
    /// still read and preferred to recomputation — it may be `Override` data, and this flag exists
    /// to save disk (not duplicate a database) without sacrificing freshness guarantees.
    ///
    /// The contract: `specs/design/record-streams/phase2-architecture.md`, §"C. `stored` and `cached`".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<bool>,

    /// The caching strategy of an evaluation of this recipe: how much of it is kept for reuse.
    ///
    /// - `all` — the result and every intermediate (predecessor boundaries, links) are registered;
    /// - `result` — the result is registered; a missing intermediate is evaluated unregistered;
    /// - `none` — nothing new is registered. The result is evaluated for the request and dropped;
    ///   a later request evaluates again or reads the stored copy.
    ///
    /// An intermediate that already exists is reused under every strategy. `true` and `false` are
    /// accepted as `all` and `none` (the boolean form of this field before strategies existed).
    /// `None` — the field absent, or `default` — means the asset manager's
    /// `recipe_cache_strategy` for a keyed asset, and its `query_cache_strategy` for a non-keyed
    /// one. A strategy is not volatility: an uncached asset is not volatile, since volatility is
    /// contagious (`assets.rs` module docs) and this is about reuse, not purity.
    ///
    /// The asset manager also writes this field on the recipe of a non-keyed dependency it
    /// constructs, recording the strategy of the asset that created it — a boundary follows its
    /// creator. See [`crate::cache_strategy`] and `specs/design/plan-policy/`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::cache_strategy::deserialize_optional_strategy"
    )]
    pub cached: Option<CacheStrategy>,
}

fn is_false(b: &bool) -> bool {
    *b == false
}

fn false_default() -> bool {
    false
}

impl Recipe {
    /// Whether this recipe declares a source: its query is only a filename (`body.glb`), with
    /// no pipeline, overrides or volatility.
    ///
    /// A source recipe computes nothing. Its value is the data stored under its key; the recipe
    /// gives it a title and a description and makes it a node of a recipe tree
    /// (`specs/design/recipe-tree/`, AC-27). Evaluating it with no stored data fails with
    /// `KeyNotFound`.
    ///
    /// A filename-only query with the extension [`crate::metadata::NODE_EXTENSION`] (`1.node`) is
    /// not a source but an *empty node*: it evaluates to the empty value (design
    /// `strict-tree-editing`, AC-5).
    pub fn is_source_declaration(&self) -> bool {
        if self.pipeline.is_some()
            || !self.arguments.is_empty()
            || !self.links.is_empty()
            || self.volatile
        {
            return false;
        }
        let Ok(query) = parse_query(&self.query) else {
            return false;
        };
        match query.segments.as_slice() {
            [crate::query::QuerySegment::Transform(t)] => {
                !query.rooted
                    && t.header.is_none()
                    && t.query.is_empty()
                    && t.filename.as_ref().is_some_and(|f| f.extension().as_deref() != Some(crate::metadata::NODE_EXTENSION))
            }
            _ => false,
        }
    }

    /// Creates a recipe after parsing and encoding `query`.
    pub fn new(query: String, title: String, description: String) -> Result<Recipe, Error> {
        Ok(Recipe {
            query: parse_query(&query)?.encode(),
            pipeline: None,
            title,
            description,
            arguments: HashMap::new(),
            links: HashMap::new(),
            cwd: None,
            volatile: false,
            has_circular_dependencies: false,
            circular_dependency_key: None,
            expires: Expires::Never,
            stored: None,
            cached: None,
        })
    }

    /// Adds or replaces a named JSON-value override.
    pub fn with_argument(mut self, name: String, value: Value) -> Self {
        self.arguments.insert(name, value);
        self
    }

    /// Adds or replaces a named encoded query-link override.
    ///
    /// The link is parsed later by [`Self::to_plan`].
    pub fn with_link(mut self, name: String, value: String) -> Self {
        self.links.insert(name, value);
        self
    }

    /// Parses the stored query text.
    pub fn get_query(&self) -> Result<Query, Error> {
        parse_query(&self.query)
    }

    /// Returns the query filename, if present.
    ///
    /// Provider-backed recipes normally need a filename so they can be addressed in a directory;
    /// ad-hoc recipes do not.
    pub fn filename(&self) -> Result<Option<ResourceName>, Error> {
        let from_query = self.get_query()?.filename();
        match (&from_query, &self.pipeline) {
            (None, Some(p)) if self.query.is_empty() => {
                Ok(p.filename.as_ref().map(|f| ResourceName::new(f.clone())))
            }
            _ => Ok(from_query),
        }
    }

    /// Returns the query filename extension, if present (the pipeline's, for a recipe that is
    /// only a pipeline).
    pub fn extension(&self) -> Result<Option<String>, Error> {
        Ok(self.filename()?.and_then(|f| f.extension()))
    }

    /// The recipe's `pipeline` followed by its query, as one pipeline; `None` without a pipeline.
    ///
    /// Refused when the pipeline has a placeholder, when it has a filename while a query is
    /// present, when the query starts with a resource (the pipeline's state would be discarded),
    /// or when `arguments` or `links` have no query to override (AC-15).
    pub fn combined_pipeline(&self) -> Result<Option<crate::pipeline::Pipeline>, Error> {
        use crate::pipeline::{ElementKind, Located};
        let Some(pipeline) = &self.pipeline else {
            return Ok(None);
        };
        if let Some(name) = pipeline.placeholders().into_iter().next() {
            return Err(Error::invalid_pipeline(format!(
                "placeholder '{name}' in a recipe pipeline: a recipe takes literal values only"
            )));
        }
        let query = self.get_query()?;
        if query.is_empty() {
            if self.has_arguments() {
                return Err(Error::invalid_pipeline(
                    "recipe arguments and links override the query's last action, but the \
                     recipe has no query"
                        .to_string(),
                ));
            }
            return Ok(Some(pipeline.clone()));
        }
        if pipeline.filename.is_some() {
            return Err(Error::invalid_pipeline(
                "a recipe pipeline followed by a query takes its filename from the query"
                    .to_string(),
            ));
        }
        if matches!(
            query.segments.first(),
            Some(crate::query::QuerySegment::Resource(_))
        ) {
            return Err(Error::invalid_pipeline(format!(
                "the recipe query '{}' starts with a resource, which discards the state of the \
                 pipeline before it",
                query.encode()
            )));
        }
        let mut tail = crate::pipeline::Pipeline::try_from(&query)?;
        let mut combined = pipeline.clone();
        combined.filename = tail.filename.take();
        if tail.realm == combined.realm {
            combined.elements.append(&mut tail.elements);
        } else {
            combined
                .elements
                .push(Located::new(ElementKind::Pipeline(tail)));
        }
        Ok(Some(combined))
    }

    /// Returns the data format the recipe's query declares: its filename extension.
    ///
    /// `None` when the query has no filename. An absent format means "no format was chosen", so
    /// the value's own default applies when it is serialized (`State::effective_data_format`);
    /// declaring a placeholder such as `bin` here would override that default with a format the
    /// value usually cannot be written in. The extension
    /// [`crate::metadata::NODE_EXTENSION`] declares no format either (`1.node` is written in its
    /// value's default format and read back by its metadata).
    pub fn data_format(&self) -> Result<Option<String>, Error> {
        Ok(self
            .extension()?
            .filter(|e| e != crate::metadata::NODE_EXTENSION))
    }

    //TODO: specify icons in recipes.yaml?
    /// Returns the Unicode icon associated with the query filename extension.
    ///
    /// Invalid queries and filenames without extensions use the default icon.
    pub fn unicode_icon(&self) -> String {
        if let Ok(Some(extension)) = self.extension() {
            crate::icons::file_extension_to_unicode_icon(&extension).to_owned()
        } else {
            crate::icons::DEFAULT_ICON.to_owned()
        }
    }

    /// Returns whether the recipe contains any value or link overrides.
    pub fn has_arguments(&self) -> bool {
        !self.arguments.is_empty() || !self.links.is_empty()
    }
    /// Returns whether the recipe contains a valid query, no overrides and no pipeline.
    pub fn is_pure_query(&self) -> bool {
        !self.has_arguments() && self.pipeline.is_none() && self.get_query().is_ok()
    }

    // TODO: Non-persistent recipes. Aliases definitely would benefit from this.
    /// Returns the logical key represented by a pure key query.
    /// A recipe returning a `Some` key is effectively an alias for another keyed asset.
    /// Recipes with overrides are not pure and return `None`. When `cwd` is present, relative keys
    /// are converted to absolute logical form.
    pub fn key(&self) -> Result<Option<Key>, Error> {
        let query = self.get_query()?;
        if !self.has_arguments() && self.pipeline.is_none() {
            if let Some(key) = query.key() {
                if let Some(cwd) = &self.cwd {
                    let cwd = parse_key(cwd)?;
                    return Ok(Some(key.to_absolute(&cwd)));
                } else {
                    return Ok(Some(key));
                }
            }
        }
        Ok(None)
    }

    /// Builds a preliminary plan and applies named overrides to its last action.
    ///
    /// Placeholders are allowed during the initial build. Every override name must resolve on the
    /// last action or this returns an error; earlier actions are deliberately not searched. Link
    /// text is parsed here. When `cwd` is present, the resulting plan records it as one leading
    /// executable [`Step::SetCwd`] and one planning [`Step::Info`] without resolving any
    /// query-derived operand. This method neither finalizes dependencies nor executes the plan.
    ///
    /// It also folds two facts onto the plan that nothing downstream could recover, because
    /// neither appears in the recipe's query:
    ///
    /// - [`Plan::prologue_steps`], counting the `SetCwd` prefix. Inserted at index 0 *after*
    ///   building, it shifts every step the builder emitted, so freezing has to advance over it
    ///   before resolving the recorded predecessor — and a boundary query frozen one CWD short
    ///   silently loses its folder.
    /// - The recipe's own [`Self::volatile`] and [`Self::expires`], as
    ///   [`Plan::is_volatile`], [`Plan::expires`] and a
    ///   [`crate::plan::VolatilitySource::Declared`] source. Without this a recipe preview
    ///   under-reports both, and no consumer can ask the plan whether it is volatile.
    pub fn to_plan(&self, cmr: &CommandMetadataRegistry) -> Result<Plan, Error> {
        let query = self.get_query()?;
        let mut plan = match self.combined_pipeline()? {
            Some(combined) => crate::pipeline::PipelinePlanBuilder::new(cmr)
                .with_placeholders_allowed()
                .plan_pipeline(&combined)?,
            None => crate::pipeline::PipelinePlanBuilder::new(cmr)
                .with_placeholders_allowed()
                .plan_query(&query)?,
        };

        // Overrides apply in name order, so warnings and the first reported error do not depend
        // on `HashMap` iteration order. A name must be one of the arguments of the command the
        // query named (for an alias, the alias's own arguments: its head slots are fixed).
        let command = plan.last_action_command(cmr);
        let mut names: Vec<&String> = self.arguments.keys().collect();
        names.sort();
        for name in names {
            let value = &self.arguments[name];
            let arg = overridable_argument(command.as_ref(), name, &query)?;
            match convert_override(arg, value).map_err(|e| e.with_query(&query))? {
                ConvertedOverride::Value(converted, note) => {
                    if let Some(note) = note {
                        plan.init_warning(note);
                    }
                    if !(plan.override_value(name, converted)) {
                        return Err(not_in_last_action("Argument", name, &query));
                    }
                }
                ConvertedOverride::Link(link, note) => {
                    if let Some(note) = note {
                        plan.init_warning(note);
                    }
                    if !(plan.override_link(name, link)) {
                        return Err(not_in_last_action("Argument", name, &query));
                    }
                }
                ConvertedOverride::Pipeline(pipeline, note) => {
                    if let Some(note) = note {
                        plan.init_warning(note);
                    }
                    if !(plan.override_pipeline(name, pipeline)) {
                        return Err(not_in_last_action("Argument", name, &query));
                    }
                }
            }
        }
        let mut link_names: Vec<&String> = self.links.keys().collect();
        link_names.sort();
        for name in link_names {
            overridable_argument(command.as_ref(), name, &query)?;
            if !(plan.override_link(name, parse_query(&self.links[name])?)) {
                return Err(not_in_last_action("Link", name, &query));
            }
        }
        if self.has_arguments() {
            // Overrides patch the last action, so its query text no longer describes what runs.
            // Earlier actions are untouched: their prefixes still name exactly what a cut would
            // evaluate, so they keep their queries.
            if let Some(Step::Action { query, .. }) = plan
                .steps
                .iter_mut()
                .rev()
                .find(|step| matches!(step, Step::Action { .. }))
            {
                *query = None;
            }
        }

        // A recipe's own declarations are not in its query, so nothing downstream can recover
        // them from the plan: fold them in here, where the recipe is in hand.
        if self.volatile || self.expires.is_volatile() {
            plan.is_volatile = true;
            // Whole-plan, not positional — see `VolatilitySource`. This is what stops a
            // predecessor boundary being cut out of a plan the author declared volatile.
            plan.upgrade_volatility_source(VolatilitySource::Declared);
        }
        if !self.expires.is_never() {
            // What this field's own documentation already promised: "Recipe-level expiration
            // combined with finalized plan expiration."
            plan.expires = plan.expires.clone().combine(self.expires.clone());
        }

        if let Some(cwd) = self.get_cwd()? {
            plan.steps.insert(0, Step::SetCwd(cwd.clone()));
            // The prefix shifts every step the builder emitted, so the recorded predecessor range
            // has to move with it. Leaving it stale makes `cut_predecessor` split in the wrong
            // place and keep the predecessor's own action, which then runs twice.
            if plan.predecessor.is_some() {
                plan.predecessor_steps += 1;
            }
            // Not emitted by the builder for the query, so freezing must advance over it before
            // resolving the recorded predecessor.
            plan.prologue_steps += 1;
            plan.init_info(format!("Recipe set CWD to '{}'", cwd.encode()));
        }

        plan.check_consistent()?;
        Ok(plan)
    }

    /// Builds the plan for a recipe that is *stored at* `key`, rejecting one that requires an
    /// evaluation payload.
    ///
    /// Keys are a payload boundary: a key names a single shared asset, while a payload is
    /// supplied per evaluation, so a keyed recipe requiring one would need a global payload —
    /// which this design does not provide. Rejecting here surfaces the problem against the
    /// recipe that caused it, rather than as an obscure injection failure during evaluation.
    ///
    /// Note this cannot be folded into [`Self::to_plan`]: [`Self::key`] reports the key of the
    /// recipe's *query*, which is unrelated to the key the recipe is registered under. Only the
    /// caller that looked the recipe up knows that key.
    pub fn to_plan_for_key(&self, cmr: &CommandMetadataRegistry, key: &Key) -> Result<Plan, Error> {
        let plan = self.to_plan(cmr)?;
        if plan.payload_required.is_required() {
            return Err(Error::general_error(format!(
                "Recipe for key '{}' requires an evaluation payload, but keyed recipes cannot \
                 receive one: a key identifies a single shared asset, while a payload is \
                 supplied per evaluation. Remove the 'payload: required' commands from this \
                 recipe, or evaluate the query directly with EnvRef::evaluate_immediately \
                 instead of storing it as a recipe.",
                key
            ))
            .with_key(key));
        }
        Ok(plan)
    }

    /// Parses the logical working key, if set.
    ///
    /// Providers normally set it to the directory containing `recipes.yaml`. It is used to
    /// resolve relative keys in the recipe query and links.
    pub fn get_cwd(&self) -> Result<Option<Key>, Error> {
        if let Some(cwd) = &self.cwd {
            Ok(Some(parse_key(cwd)?))
        } else {
            Ok(None)
        }
    }

    /// Returns whether the produced value should be written to the store.
    ///
    /// Returns `true` when `stored` is absent or `Some(true)`, `false` when `Some(false)`.
    /// An existing stored copy is still read and preferred to recomputation.
    pub fn stored(&self) -> bool {
        self.stored.unwrap_or(true)
    }

    /// This recipe's caching strategy, falling back to `default` (the asset manager's default
    /// for the asset's kind) when it states none.
    pub fn effective_cache_strategy(&self, default: CacheStrategy) -> CacheStrategy {
        self.cached.unwrap_or(default)
    }

    /// The metadata `cached` flag this recipe alone implies for its own result: `Some(false)` for
    /// an explicit `none`, `Some(true)` for an explicit `result` or `all`, and `None` when it
    /// states no strategy, since that depends on the manager's default, which a recipe cannot see.
    /// The asset manager records `Some(false)` itself on any asset it does not register.
    pub(crate) fn explicit_cached_flag(&self) -> Option<bool> {
        self.cached.map(CacheStrategy::keeps_result)
    }

    /// Derives the logical storage key from `cwd` and the query filename.
    ///
    /// This is descriptive only and performs no write.
    pub fn store_to_key(&self) -> Result<Option<Key>, Error> {
        let filename = self.filename()?;
        let cwd = self.get_cwd()?;
        if let (Some(filename), Some(cwd)) = (filename, cwd) {
            Ok(Some(cwd.join(filename.name)))
        } else {
            Ok(None)
        }
    }

    /// Creates recipe-status asset information without evaluating or loading an asset.
    pub fn get_asset_info(&self) -> Result<AssetInfo, Error> {
        let mut asset_info = AssetInfo::new();
        asset_info.key = None; // Key is not known to the recipe
        if self.is_pure_query() {
            asset_info.query = if let Ok(query) = self.get_query() {
                Some(query)
            } else {
                None
            };
        }
        asset_info.message = "Recipe available".to_string();
        asset_info.title = self.title.clone();
        asset_info.description = self.description.clone();
        asset_info.filename = self.filename()?.map(|f| f.name);
        asset_info.data_format = self.data_format()?;
        asset_info.is_error = false;
        asset_info.is_dir = false;
        asset_info.status = Status::Recipe;
        asset_info.unicode_icon = self.unicode_icon();
        asset_info.stored = self.stored;
        asset_info.cached = self.explicit_cached_flag();
        Ok(asset_info)
    }
}

impl fmt::Display for Recipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_yaml::to_string(self) {
            Ok(yaml) => write!(f, "{}", yaml),
            Err(e) => write!(f, "<Failed to serialize Recipe: {}>", e),
        }
    }
}

impl From<&Query> for Recipe {
    fn from(query: &Query) -> Self {
        Recipe {
            pipeline: None,
            query: query.encode(),
            title: "Ad-hoc query".to_string(),
            description: "".to_string(),
            arguments: HashMap::new(),
            links: HashMap::new(),
            cwd: None,
            volatile: false,
            has_circular_dependencies: false,
            circular_dependency_key: None,
            expires: Expires::Never,
            stored: None,
            cached: None,
        }
    }
}

impl From<Query> for Recipe {
    fn from(query: Query) -> Self {
        Recipe {
            pipeline: None,
            query: query.encode(),
            title: "Ad-hoc query".to_string(),
            description: "".to_string(),
            arguments: HashMap::new(),
            links: HashMap::new(),
            cwd: None,
            volatile: false,
            has_circular_dependencies: false,
            circular_dependency_key: None,
            expires: Expires::Never,
            stored: None,
            cached: None,
        }
    }
}

impl From<Key> for Recipe {
    fn from(key: Key) -> Self {
        Recipe {
            pipeline: None,
            query: Query::from(key).encode(),
            title: "Ad-hoc key-query".to_string(),
            description: "".to_string(),
            arguments: HashMap::new(),
            links: HashMap::new(),
            cwd: None,
            volatile: false,
            has_circular_dependencies: false,
            circular_dependency_key: None,
            expires: Expires::Never,
            stored: None,
            cached: None,
        }
    }
}

impl From<&Key> for Recipe {
    fn from(key: &Key) -> Self {
        Recipe {
            pipeline: None,
            query: Query::from(key).encode(),
            title: "Ad-hoc key-query".to_string(),
            description: "".to_string(),
            arguments: HashMap::new(),
            links: HashMap::new(),
            cwd: None,
            volatile: false,
            has_circular_dependencies: false,
            circular_dependency_key: None,
            expires: Expires::Never,
            stored: None,
            cached: None,
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
/// Asynchronous lookup and planning interface for recipes registered at logical keys.
/// A recipe provider can be understood as a logical overlay of recipes on top of a store.
/// Asset manager unites the store and recipe provider into a single interface.
/// The recipe provider parametrizes what recipes are available and how they are specified.
/// E.g., in case if you need automatically generated recipes or a custome file format for specifying the recipes,
/// this can be achieved by a custom recipe provider (implementing this trait).
///
/// Directory methods operate on the parent directory key, while `recipe`, `recipe_opt`, and
/// `recipe_plan` operate on a complete asset key including its filename. Implementations should
/// distinguish a missing recipe from provider failures: `recipe_opt` returns `Ok(None)` only for
/// absence, while I/O and parsing failures may still be errors.
pub trait AsyncRecipeProvider<E: Environment>:
    crate::maybe_send::MaybeSend + crate::maybe_send::MaybeSync
{
    /// Returns whether the directory represented by `key` has a recipe collection.
    async fn has_recipes(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error>;
    /// Lists filenames of recipe-backed assets in the directory represented by `key`.
    async fn assets_with_recipes(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<Vec<ResourceName>, Error>;
    /// Builds a dependency-analyzed plan for the recipe registered at `key`.
    ///
    /// A missing recipe is an error. This convenience performs more analysis than
    /// [`Recipe::to_plan`] but is not a substitute for complete execution finalization.
    async fn recipe_plan(&self, key: &Key, envref: EnvRef<E>) -> Result<Plan, Error>;
    /// Returns the recipe registered at `key`, or an error when it is absent.
    async fn recipe(&self, key: &Key, envref: EnvRef<E>) -> Result<Recipe, Error>;
    /// Returns the recipe registered at `key`, or `None` when it is absent.
    ///
    /// Provider I/O, decoding, and validation failures remain errors.
    async fn recipe_opt(&self, key: &Key, envref: EnvRef<E>) -> Result<Option<Recipe>, Error>;
    /// Whether `key` is among the assets its directory **shows** — the entries
    /// [`Self::assets_with_recipes`] lists for `key.parent()`. See [`Self::can_make`] for the
    /// weaker question "can it be produced".
    async fn contains(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        if let Some(name) = key.filename() {
            let parent_key = key.parent();
            if self.has_recipes(&parent_key, envref.clone()).await? {
                let recipes = self
                    .assets_with_recipes(&parent_key, envref.clone())
                    .await?;
                return Ok(recipes.iter().any(|resourcename| resourcename == name));
            } else {
                return Ok(false);
            }
        } else {
            Ok(false)
        }
    }
    /// Whether this provider can **produce** `key`: every key [`Self::contains`] reports, plus
    /// keys made on demand without being listed (e.g. template-generated names). Must be `true`
    /// whenever `contains` is. Override only with a cheaper test giving the same answer.
    async fn can_make(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        Ok(self.recipe_opt(key, envref).await?.is_some())
    }
    /// The contents of directory `dir`, or of something below it, changed. Called by the asset
    /// manager after every write or removal it mediates, with the written key's parent. A
    /// provider caching directory-derived state drops it for `dir` and its subtree. The default
    /// does nothing.
    async fn directory_changed(&self, dir: &Key) {
        let _ = dir;
    }
    /// Describes the recipe registered at `key` and includes planning diagnostics.
    ///
    /// The returned [AssetInfo] may serve as a quick preview of the asset (recipe).
    /// This reports recipe availability; it does not prove that an evaluated or persisted asset
    /// exists at the key.
    async fn get_asset_info(&self, key: &Key, envref: EnvRef<E>) -> Result<AssetInfo, Error> {
        eprintln!("Getting asset info for recipe at key {}", key);
        let recipe = self.recipe(key, envref.clone()).await?;
        let mut asset_info = recipe.get_asset_info()?;
        match crate::interpreter::make_recipe_plan(envref, &recipe, key).await {
            Ok(plan) => {
                asset_info.is_volatile = plan.is_volatile;
                // Currently always `None`, and deliberately kept: `make_recipe_plan` builds the
                // plan with `to_plan_for_key`, which rejects a recipe requiring a payload — keys are a
                // payload boundary. A payload-requiring recipe therefore takes the `Err` arm
                // below and is reported as an error, never reaching this projection. The line
                // stays so the three plan-derived fields are projected consistently and so this
                // stays correct if the boundary rule ever changes; do not write a test expecting
                // a non-`None` value here.
                asset_info.payload_required = plan.payload_required;
                asset_info.expires = plan.expires;
                if let Some(error) = plan.error {
                    asset_info.is_error = true;
                    asset_info.message = error.message.clone();
                    asset_info.error_data = Some(error);
                } else if plan.init_steps.iter().any(|step| step.is_error()) {
                    asset_info.is_error = true;
                }
            }
            Err(error) => {
                asset_info.is_error = true;
                asset_info.message = error.message.clone();
                asset_info.error_data = Some(error);
            }
        }
        asset_info.key = Some(key.clone());
        Ok(asset_info)
    }
}

impl Recipe {
    /// The recipe's plan for `key` (or, without a key, its ad-hoc plan) with dependency analysis,
    /// as [`DefaultRecipeProvider`] builds it. For a recipe provider outside this crate (a Python
    /// one, `specs/design/liquers-py-recipes/`), so its `recipe_plan` matches the built-in one.
    ///
    /// A failing dependency analysis (a cycle, for one) is returned as `Err`, as `make_plan`
    /// returns it for a query. With a key this is `interpreter::make_recipe_plan`.
    pub async fn plan_with_dependencies<E: Environment>(
        &self,
        envref: EnvRef<E>,
        key: Option<&Key>,
    ) -> Result<Plan, Error> {
        match key {
            Some(key) => crate::interpreter::make_recipe_plan(envref, self, key).await,
            None => {
                let mut plan = self.to_plan(envref.get_command_metadata_registry())?;
                analyze_plan_dependencies(envref, &mut plan, None).await?;
                Ok(plan)
            }
        }
    }
}

/// Provider used when an environment has no configured recipes.
///
/// Directory and optional lookups are empty; required recipe and plan lookups return errors.
pub struct TrivialRecipeProvider;

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<E: Environment> AsyncRecipeProvider<E> for TrivialRecipeProvider {
    async fn assets_with_recipes(
        &self,
        _key: &Key,
        _envref: EnvRef<E>,
    ) -> Result<Vec<ResourceName>, Error> {
        Ok(Vec::new())
    }

    async fn recipe_plan(&self, key: &Key, _envref: EnvRef<E>) -> Result<Plan, Error> {
        return Err(Error::general_error(format!(
            "No recipe plans defined by the trivial recipe provider; key '{}'",
            key
        ))
        .with_key(key));
    }

    async fn recipe(&self, key: &Key, _envref: EnvRef<E>) -> Result<Recipe, Error> {
        return Err(Error::general_error(format!(
            "No recipes defined by the trivial recipe provider; key '{}'",
            key
        ))
        .with_key(key));
    }

    async fn recipe_opt(&self, _key: &Key, _envref: EnvRef<E>) -> Result<Option<Recipe>, Error> {
        Ok(None)
    }

    async fn has_recipes(&self, _key: &Key, _envref: EnvRef<E>) -> Result<bool, Error> {
        Ok(false)
    }
}

/// The filename the text of a query that does not parse ends with, `…/name.ext`, when it is a
/// plain resource name with an extension (design `strict-tree-editing`, AC-10).
fn trailing_filename(query: &str) -> Option<String> {
    let last = query.trim().rsplit('/').next()?;
    let (stem, extension) = last.rsplit_once('.')?;
    let plain = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_alphanumeric() || c == '_');
    (plain(stem) && plain(extension) && crate::escape::is_resource_name(last)).then(|| last.to_owned())
}

/// Store-backed provider using one `recipes.yaml` file per logical directory.
///
/// Each file deserializes as [`RecipeList`]. Recipe query filenames identify the assets exposed in
/// that directory, and the directory key is installed as each recipe's working key.
///
/// Parsed directories are cached. Every lookup still reads the stored `recipes.yaml` bytes and
/// compares them with the cached copy, so a change — including one made behind Liquers' back — is
/// seen at the next lookup, exactly as without the cache; what a hit saves is the YAML parse
/// (`specs/design/dependency-chain-analysis-cost/`).
#[derive(Debug, Default)]
pub struct DefaultRecipeProvider {
    cache: scc::HashMap<Key, Arc<CachedRecipes>>,
    /// YAML parses performed, for tests that check the cache is hit.
    #[cfg(test)]
    parses: std::sync::atomic::AtomicUsize,
}

/// One directory's parsed `recipes.yaml`, with the bytes it was parsed from.
#[derive(Debug)]
struct CachedRecipes {
    bytes: Vec<u8>,
    /// With `cwd` already set to the directory.
    list: RecipeList,
    /// Filename to index into `list.recipes`; the first recipe with a name wins, as in
    /// [`RecipeList::get`].
    by_name: HashMap<String, usize>,
}

impl CachedRecipes {
    fn get(&self, name: &str) -> Option<&Recipe> {
        self.by_name.get(name).map(|index| &self.list.recipes[*index])
    }
}

impl DefaultRecipeProvider {
    /// A provider with nothing cached yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The parsed recipes of directory `key`, from the cache when the stored bytes are unchanged.
    ///
    /// Every store read failure — not only a missing file — is an empty recipe list, which is not
    /// cached. Malformed YAML is an error, and is not cached either.
    async fn cached_recipes<E: Environment>(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<Arc<CachedRecipes>, Error> {
        let recipes_key = key.join("recipes.yaml");
        let bytes = match envref.get_async_store().get_bytes(&recipes_key).await {
            Ok(bytes) => bytes,
            // Only "nothing there" reads as no recipes: a missing file, or a key the store does
            // not support (as `has_recipes` answers). Any other failure is an error, and is not
            // cached, so a later successful read is parsed.
            Err(error)
                if matches!(
                    error.error_type,
                    ErrorType::KeyNotFound | ErrorType::KeyNotSupported
                ) =>
            {
                return Ok(Arc::new(CachedRecipes {
                    bytes: Vec::new(),
                    list: RecipeList::new(),
                    by_name: HashMap::new(),
                }))
            }
            Err(error) if error.key.is_none() => return Err(error.with_key(&recipes_key)),
            Err(error) => return Err(error),
        };
        if let Some(cached) = self.cache.read_async(key, |_, entry| entry.clone()).await {
            if cached.bytes == bytes {
                return Ok(cached);
            }
        }
        #[cfg(test)]
        self.parses
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut list: RecipeList = serde_yaml::from_slice(&bytes)
            .map_err(|e| Error::general_error(format!("Error parsing recipes: {}", e)))?;
        // A tree that fails its check is served as plain recipes, not refused (design
        // `strict-tree-editing`, AC-8, replacing `recipe-tree` AC-24): the check describes the
        // folder, and the editors show its findings. Nothing at evaluation reads `tree`.
        list.set_cwd(key.encode()).map_err(|e| e.with_key(key))?;
        let mut by_name = HashMap::new();
        for (index, recipe) in list.recipes.iter().enumerate() {
            match recipe.filename() {
                Ok(Some(filename)) => {
                    by_name.entry(filename.name).or_insert(index);
                }
                Ok(None) => {}
                // A query that does not parse is still served under the filename its text ends
                // with, so that key is an error asset carrying the parse error (AC-10).
                Err(_) => {
                    if let Some(filename) = trailing_filename(&recipe.query) {
                        by_name.entry(filename).or_insert(index);
                    }
                }
            }
        }
        let entry = Arc::new(CachedRecipes {
            bytes,
            list,
            by_name,
        });
        self.cache.upsert_async(key.clone(), entry.clone()).await;
        Ok(entry)
    }

    /// Loads and parses `<key>/recipes.yaml`, then assigns `key` as every recipe's `cwd`.
    ///
    /// Only a missing file, or a key the store does not support, reads as an empty list; any
    /// other read failure is an error carrying the `recipes.yaml` key. Malformed YAML is an error
    /// too.
    pub async fn get_recipes<E: Environment>(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<RecipeList, Error> {
        Ok(self.cached_recipes(key, envref).await?.list.clone())
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<E: Environment> AsyncRecipeProvider<E> for DefaultRecipeProvider {
    async fn assets_with_recipes(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<Vec<ResourceName>, Error> {
        if self.has_recipes(key, envref.clone()).await? {
            let recipes = self.get_recipes(key, envref.clone()).await?;
            let mut assets = Vec::new();
            for recipe in recipes.recipes {
                if let Ok(Some(filename)) = recipe.filename() {
                    assets.push(filename);
                }
            }
            Ok(assets)
        } else {
            Ok(Vec::new())
        }
    }

    // TODO: Not used at the moment - consider removing
    /// Fetches the keyed recipe and builds its dependency-analyzed plan.
    async fn recipe_plan(&self, key: &Key, envref: EnvRef<E>) -> Result<Plan, Error> {
        if let Some(filename) = key.filename() {
            let recipes = self.get_recipes(&key.parent(), envref.clone()).await?;
            let recipe = recipes.get(&filename.name).ok_or(
                Error::general_error(format!("No recipe found for key {} (recipe plan)", key))
                    .with_key(key),
            )?;
            crate::interpreter::make_recipe_plan(envref, recipe, key)
                .await
                .map_err(|e| e.with_key(key))
        } else {
            return Err(
                Error::general_error(format!("No filename in key '{}'", key)).with_key(key),
            );
        }
    }

    async fn recipe(&self, key: &Key, envref: EnvRef<E>) -> Result<Recipe, Error> {
        if let Some(filename) = key.filename() {
            let recipes = self.cached_recipes(&key.parent(), envref).await?;
            recipes.get(&filename.name).map_or(
                Err(Error::general_error(format!("No recipe found for key {}", key)).with_key(key)),
                |recipe| Ok(recipe.clone()),
            )
        } else {
            return Err(
                Error::general_error(format!("No filename in key '{}'", key)).with_key(key),
            );
        }
    }

    async fn recipe_opt(&self, key: &Key, envref: EnvRef<E>) -> Result<Option<Recipe>, Error> {
        if let Some(filename) = key.filename() {
            let parent_key = key.parent();
            if self.has_recipes(&parent_key, envref.clone()).await? {
                let recipes = self.cached_recipes(&parent_key, envref).await?;
                return Ok(recipes.get(&filename.name).cloned());
            }
        }
        Ok(None)
    }

    /// `false` when the store refuses the `recipes.yaml` key as unsupported, not an error: a key
    /// the store cannot hold cannot hold a recipe list. A store router answers so for any key no
    /// member covers — an `http` store serving a fixed key list, for one — and every `-R/` query
    /// under such a folder asks this first.
    async fn has_recipes(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        match envref
            .get_async_store()
            .contains(&key.join("recipes.yaml"))
            .await
        {
            Ok(found) => Ok(found),
            Err(error) if error.error_type == ErrorType::KeyNotSupported => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
/// Serialized root of a `recipes.yaml` file.
/// It can also be used as a general collection of recipes (e.g. for batch processing).
pub struct RecipeList {
    /// The `tree:` section: the folder is a self-contained recipe tree
    /// ([`crate::recipe_tree`]). Absent, the list reads exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<crate::recipe_tree::TreeDeclaration>,
    /// Recipes in file order.
    pub recipes: Vec<Recipe>,
}

impl RecipeList {
    /// Creates an empty recipe list.
    pub fn new() -> Self {
        RecipeList {
            tree: None,
            recipes: Vec::new(),
        }
    }

    /// Appends a recipe, preserving file order.
    pub fn add_recipe(&mut self, recipe: Recipe) {
        self.recipes.push(recipe);
    }

    /// Returns the number of recipes, including entries without valid filenames.
    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    /// Finds the first recipe whose parsed query filename equals `name`.
    ///
    /// Recipes with invalid queries or no filename are skipped.
    pub fn get(&self, name: &str) -> Option<&Recipe> {
        self.recipes.iter().find(|r| {
            if let Ok(Some(filename)) = r.filename() {
                filename.name == name
            } else {
                false
            }
        })
    }

    /// Assigns the working key to every recipe.
    ///
    /// Fails, leaving the list unchanged, if any recipe already has one; the error names each
    /// such recipe by index, query and `cwd`.
    pub fn set_cwd(&mut self, cwd: String) -> Result<(), Error> {
        let offenders: Vec<String> = self
            .recipes
            .iter()
            .enumerate()
            .filter_map(|(index, recipe)| {
                recipe.cwd.as_ref().map(|explicit| {
                    format!(
                        "recipes[{index}] (query '{}') sets cwd '{explicit}'",
                        recipe.query
                    )
                })
            })
            .collect();
        if !offenders.is_empty() {
            return Err(Error::not_supported(format!(
                "CWD can't be explicitly specified in a recipe: {}",
                offenders.join("; ")
            )));
        }
        for recipe in &mut self.recipes {
            recipe.cwd = Some(cwd.clone());
        }
        Ok(())
    }
}

/// Names one of the built-in recipe providers, so a configuration document can select one by
/// name rather than by constructing a Rust value.
///
/// The set is deliberately closed. A host that supplies its own [`AsyncRecipeProvider`] still
/// passes it to the environment directly — custom providers are too varied to be named here, and
/// there is no registration hook.
///
/// # Spelling
///
/// The lowercase spelling is the durable part: `default` and `trivial`, with `none` and
/// `no_recipes` accepted as aliases for `trivial` on input. Serialization always emits the
/// canonical name.
///
/// ```
/// use liquers_core::recipes::RecipeProviderChoice;
///
/// let choice: RecipeProviderChoice = serde_yaml::from_str("no_recipes").unwrap();
/// assert_eq!(choice, RecipeProviderChoice::Trivial);
/// assert_eq!(choice.as_str(), "trivial");
/// ```
///
/// # Default
///
/// [`RecipeProviderChoice::Default`] is the *document* default: a configuration that says nothing
/// about recipes most plausibly wants them to work. This is deliberately not the same as the
/// unconfigured default of every environment constructor, which is per-crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecipeProviderChoice {
    /// [`DefaultRecipeProvider`] — recipes read from `recipes.yaml` through the environment's store.
    #[default]
    Default,
    /// [`TrivialRecipeProvider`] — no recipes at all.
    #[serde(alias = "none", alias = "no_recipes")]
    Trivial,
}

impl RecipeProviderChoice {
    /// The provider this choice names, shared.
    pub fn provider<E: Environment>(self) -> Arc<dyn AsyncRecipeProvider<E>> {
        match self {
            RecipeProviderChoice::Default => Arc::new(DefaultRecipeProvider::new()),
            RecipeProviderChoice::Trivial => Arc::new(TrivialRecipeProvider),
        }
    }

    /// The provider this choice names, owned.
    ///
    /// The `liquers-core` environments take `Box<dyn AsyncRecipeProvider<Self>>` where
    /// `liquers-lib`'s takes `Arc<…>`, so both shapes are offered rather than forcing an
    /// `Arc::from(Box::new(…))` at the call site.
    pub fn boxed_provider<E: Environment>(self) -> Box<dyn AsyncRecipeProvider<E>> {
        match self {
            RecipeProviderChoice::Default => Box::new(DefaultRecipeProvider::new()),
            RecipeProviderChoice::Trivial => Box::new(TrivialRecipeProvider),
        }
    }

    /// The canonical name used in a configuration document.
    ///
    /// This is what [`Display`](std::fmt::Display) and serialization emit; the aliases accepted by
    /// [`FromStr`](std::str::FromStr) and deserialization are not returned here.
    pub fn as_str(self) -> &'static str {
        match self {
            RecipeProviderChoice::Default => "default",
            RecipeProviderChoice::Trivial => "trivial",
        }
    }
}

impl std::str::FromStr for RecipeProviderChoice {
    type Err = Error;

    /// Parses a canonical name or an accepted alias.
    ///
    /// Recognizes `default`, `trivial`, and the `trivial` aliases `none` and `no_recipes`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "default" => Ok(RecipeProviderChoice::Default),
            "trivial" | "none" | "no_recipes" => Ok(RecipeProviderChoice::Trivial),
            other => Err(Error::general_error(format!(
                "Unknown recipe provider '{}'; expected one of: default, trivial (aliases: none, no_recipes)",
                other
            ))),
        }
    }
}

impl fmt::Display for RecipeProviderChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `recipes:` keywords that mean "no recipes at all", accepted for the scalar form only.
const TRIVIAL_KEYWORDS: [&str; 3] = ["trivial", "none", "no_recipes"];

/// The entry type that splices the environment kind's default list into a configured list.
pub const DEFAULT_RECIPES_ENTRY: &str = "default";

/// One entry of a configured recipe provider chain (`specs/design/recipe-provider-chain-config/`).
///
/// Written either as a bare name (`manifest`) or as a map with a `type` and the provider's
/// arguments (`{type: python, object: notes}`). The two forms are the same entry: a bare name is a
/// map with no arguments, and an entry without arguments is written back as the bare name.
///
/// ```
/// use liquers_core::recipes::RecipeProviderEntry;
///
/// let bare: RecipeProviderEntry = serde_yaml::from_str("manifest").unwrap();
/// let map: RecipeProviderEntry = serde_yaml::from_str("{type: manifest}").unwrap();
/// assert_eq!(bare, map);
/// assert_eq!(serde_yaml::to_string(&map).unwrap().trim(), "manifest");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeProviderEntry {
    /// The `type:` value, naming an entry type some [`RecipeProviderFactory`] declares.
    pub provider_type: String,
    /// Every other key of the map form, in a stable order.
    pub arguments: std::collections::BTreeMap<String, Value>,
}

impl RecipeProviderEntry {
    /// An entry with no arguments.
    pub fn named(provider_type: &str) -> Self {
        RecipeProviderEntry {
            provider_type: provider_type.to_string(),
            arguments: std::collections::BTreeMap::new(),
        }
    }

    /// Adds an argument.
    pub fn with_argument(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.arguments.insert(name.to_string(), value.into());
        self
    }
}

impl serde::Serialize for RecipeProviderEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        if self.arguments.is_empty() {
            return serializer.serialize_str(&self.provider_type);
        }
        let mut map = serializer.serialize_map(Some(self.arguments.len() + 1))?;
        map.serialize_entry("type", &self.provider_type)?;
        for (name, value) in &self.arguments {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

impl<'de> serde::Deserialize<'de> for RecipeProviderEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;

        impl<'de> serde::de::Visitor<'de> for EntryVisitor {
            type Value = RecipeProviderEntry;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a recipe provider name, or a map with a `type` and its arguments")
            }

            fn visit_str<Err: serde::de::Error>(self, name: &str) -> Result<Self::Value, Err> {
                Ok(RecipeProviderEntry::named(name))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut provider_type = None;
                let mut arguments = std::collections::BTreeMap::new();
                while let Some(name) = map.next_key::<String>()? {
                    if name == "type" {
                        provider_type = Some(map.next_value::<String>()?);
                    } else {
                        arguments.insert(name, map.next_value::<Value>()?);
                    }
                }
                match provider_type {
                    Some(provider_type) => Ok(RecipeProviderEntry {
                        provider_type,
                        arguments,
                    }),
                    None => Err(serde::de::Error::custom(
                        "a recipe provider entry written as a map needs a `type`",
                    )),
                }
            }
        }

        deserializer.deserialize_any(EntryVisitor)
    }
}

/// The `recipes:` value of an environment configuration: which recipe providers the environment's
/// chain holds, in order.
///
/// | Written | Means |
/// |---|---|
/// | absent, or `default` | [`RecipesConfig::KindDefault`]: the environment kind's default list |
/// | `trivial`, `none`, `no_recipes` | an empty chain: no recipes at all |
/// | a list | exactly those entries, in that order; an entry `default` splices the kind's list |
///
/// Serialization is canonical: [`RecipesConfig::KindDefault`] writes `default` (and a containing
/// document omits the key, see [`RecipesConfig::is_kind_default`]); a chain writes a list, `[]`
/// included.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RecipesConfig {
    /// The list a document without `recipes:` means for this environment kind
    /// (`AssetManagerKind::default_recipes`).
    #[default]
    KindDefault,
    /// An explicit list of entries.
    Chain(Vec<RecipeProviderEntry>),
}

impl RecipesConfig {
    /// For `skip_serializing_if`: the default is written by leaving the key out.
    pub fn is_kind_default(&self) -> bool {
        match self {
            RecipesConfig::KindDefault => true,
            RecipesConfig::Chain(_) => false,
        }
    }
}

impl From<RecipeProviderChoice> for RecipesConfig {
    fn from(choice: RecipeProviderChoice) -> Self {
        match choice {
            RecipeProviderChoice::Default => RecipesConfig::KindDefault,
            RecipeProviderChoice::Trivial => RecipesConfig::Chain(Vec::new()),
        }
    }
}

impl serde::Serialize for RecipesConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            RecipesConfig::KindDefault => serializer.serialize_str(DEFAULT_RECIPES_ENTRY),
            RecipesConfig::Chain(entries) => entries.serialize(serializer),
        }
    }
}

impl<'de> serde::Deserialize<'de> for RecipesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RecipesVisitor;

        impl<'de> serde::de::Visitor<'de> for RecipesVisitor {
            type Value = RecipesConfig;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "`default`, `trivial` (aliases: none, no_recipes), or a list of recipe providers",
                )
            }

            fn visit_unit<Err: serde::de::Error>(self) -> Result<Self::Value, Err> {
                Ok(RecipesConfig::KindDefault)
            }

            fn visit_str<Err: serde::de::Error>(self, keyword: &str) -> Result<Self::Value, Err> {
                if keyword == DEFAULT_RECIPES_ENTRY {
                    Ok(RecipesConfig::KindDefault)
                } else if TRIVIAL_KEYWORDS.contains(&keyword) {
                    Ok(RecipesConfig::Chain(Vec::new()))
                } else {
                    Err(Err::custom(format!(
                        "unknown recipes keyword '{}'; expected default, trivial (aliases: none, \
                         no_recipes), or a list of recipe providers",
                        keyword
                    )))
                }
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element::<RecipeProviderEntry>()? {
                    if TRIVIAL_KEYWORDS.contains(&entry.provider_type.as_str()) {
                        return Err(serde::de::Error::custom(format!(
                            "'{}' is not a recipe provider; write `recipes: []` for no recipes",
                            entry.provider_type
                        )));
                    }
                    entries.push(entry);
                }
                Ok(RecipesConfig::Chain(entries))
            }
        }

        deserializer.deserialize_any(RecipesVisitor)
    }
}

/// What a [`RecipeProviderFactory`] declares about one entry type.
///
/// The argument and availability types are the store factory's, since an entry type is described
/// the same way a store type is.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct RecipeProviderTypeInfo {
    /// The `type:` value (or bare name) of an entry, e.g. `recipes_yaml`, `manifest`.
    pub provider_type: String,
    pub label: String,
    pub doc: String,
    #[serde(default)]
    pub arguments: Vec<crate::store_factory::StoreArgumentInfo>,
    #[serde(default)]
    pub availability: crate::store_factory::StoreTypeAvailability,
}

impl RecipeProviderTypeInfo {
    pub fn new(provider_type: &str) -> Self {
        RecipeProviderTypeInfo {
            provider_type: provider_type.to_string(),
            label: provider_type.to_string(),
            doc: String::new(),
            arguments: Vec::new(),
            availability: crate::store_factory::StoreTypeAvailability::Available,
        }
    }

    pub fn with_label(mut self, label: &str) -> Self {
        self.label = label.to_string();
        self
    }

    pub fn with_doc(mut self, doc: &str) -> Self {
        self.doc = doc.to_string();
        self
    }

    pub fn with_argument(mut self, argument: crate::store_factory::StoreArgumentInfo) -> Self {
        self.arguments.push(argument);
        self
    }

    /// Mark the type known but not constructible here, naming the feature or target responsible.
    pub fn unavailable(mut self, reason: &str) -> Self {
        self.availability =
            crate::store_factory::StoreTypeAvailability::Unavailable(reason.to_string());
        self
    }

    /// The configuration error building this type at `position` in a list meets, if it cannot be
    /// built here.
    pub fn unavailability_error(&self, position: usize) -> Option<Error> {
        match &self.availability {
            crate::store_factory::StoreTypeAvailability::Available => None,
            crate::store_factory::StoreTypeAvailability::Unavailable(reason) => {
                Some(Error::configuration_error(format!(
                    "Recipe provider '{}' (entry {}) is not available in this build: {}",
                    self.provider_type, position, reason
                )))
            }
        }
    }

    fn is_available(&self) -> bool {
        match self.availability {
            crate::store_factory::StoreTypeAvailability::Available => true,
            crate::store_factory::StoreTypeAvailability::Unavailable(_) => false,
        }
    }
}

/// Builds recipe providers from configured entries, for entry types the rest of the system does
/// not know about.
///
/// The recipe counterpart of [`crate::store_factory::StoreFactory`], generic over the environment
/// because a recipe provider is. No `Send`/`Sync` bound, for the same reason: a factory lives in a
/// builder and is consumed while the environment is built.
pub trait RecipeProviderFactory<E: Environment> {
    /// Entry types this factory declares.
    fn provider_types(&self) -> Vec<RecipeProviderTypeInfo>;

    /// Builds a provider from an entry whose type this factory declares.
    fn create(&self, entry: &RecipeProviderEntry)
        -> Result<Arc<dyn AsyncRecipeProvider<E>>, Error>;
}

/// Builds one recipe provider from its entry.
pub type RecipeProviderConstructor<E> =
    Box<dyn Fn(&RecipeProviderEntry) -> Result<Arc<dyn AsyncRecipeProvider<E>>, Error>>;

/// A [`RecipeProviderFactory`] assembled from named constructors.
///
/// Ordered by type name, so error messages listing the known types are deterministic.
pub struct RecipeProviderTypeMap<E: Environment> {
    entries:
        std::collections::BTreeMap<String, (RecipeProviderTypeInfo, RecipeProviderConstructor<E>)>,
}

impl<E: Environment> Default for RecipeProviderTypeMap<E> {
    fn default() -> Self {
        RecipeProviderTypeMap {
            entries: std::collections::BTreeMap::new(),
        }
    }
}

impl<E: Environment> RecipeProviderTypeMap<E> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_provider_type(
        mut self,
        info: RecipeProviderTypeInfo,
        create: RecipeProviderConstructor<E>,
    ) -> Self {
        self.entries
            .insert(info.provider_type.clone(), (info, create));
        self
    }
}

impl<E: Environment> RecipeProviderFactory<E> for RecipeProviderTypeMap<E> {
    fn provider_types(&self) -> Vec<RecipeProviderTypeInfo> {
        self.entries
            .values()
            .map(|(info, _)| info.clone())
            .collect()
    }

    fn create(
        &self,
        entry: &RecipeProviderEntry,
    ) -> Result<Arc<dyn AsyncRecipeProvider<E>>, Error> {
        match self.entries.get(entry.provider_type.as_str()) {
            Some((_, create)) => create(entry),
            None => Err(unknown_recipe_provider_error(
                entry,
                None,
                &self.provider_types(),
            )),
        }
    }
}

/// Several factories consulted in order; the **first** that declares an entry type builds it.
///
/// Assembled like [`crate::store_factory::ChainedStoreFactory`]: an integration's factory is
/// chained before a library's, and a library's before core's, so a name can be overridden by
/// chaining earlier.
pub struct ChainedRecipeProviderFactory<E: Environment> {
    factories: Vec<Box<dyn RecipeProviderFactory<E>>>,
}

impl<E: Environment> Default for ChainedRecipeProviderFactory<E> {
    fn default() -> Self {
        ChainedRecipeProviderFactory {
            factories: Vec::new(),
        }
    }
}

impl<E: Environment> ChainedRecipeProviderFactory<E> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consults `factory` after everything already in the chain.
    pub fn chain(mut self, factory: Box<dyn RecipeProviderFactory<E>>) -> Self {
        self.factories.push(factory);
        self
    }

    /// Consults `factory` before everything already in the chain.
    pub fn chain_first(mut self, factory: Box<dyn RecipeProviderFactory<E>>) -> Self {
        self.factories.insert(0, factory);
        self
    }

    /// The declaration of `provider_type` this chain dispatches to, with its factory.
    fn declaring(
        &self,
        provider_type: &str,
    ) -> Option<(&dyn RecipeProviderFactory<E>, RecipeProviderTypeInfo)> {
        self.factories.iter().find_map(|factory| {
            factory
                .provider_types()
                .into_iter()
                .find(|info| info.provider_type == provider_type)
                .map(|info| (factory.as_ref(), info))
        })
    }

    /// Builds the entry at `position` of a list, with errors naming the entry and its position.
    fn create_at(
        &self,
        entry: &RecipeProviderEntry,
        position: usize,
    ) -> Result<Arc<dyn AsyncRecipeProvider<E>>, Error> {
        match self.declaring(&entry.provider_type) {
            Some((factory, info)) => match info.unavailability_error(position) {
                Some(error) => Err(error),
                None => factory.create(entry).map_err(|mut error| {
                    error.message = format!(
                        "Recipe provider '{}' (entry {}): {}",
                        entry.provider_type, position, error.message
                    );
                    error
                }),
            },
            None => Err(unknown_recipe_provider_error(
                entry,
                Some(position),
                &self.provider_types(),
            )),
        }
    }
}

impl<E: Environment> RecipeProviderFactory<E> for ChainedRecipeProviderFactory<E> {
    /// The union, earlier members winning, so the list matches the dispatch.
    fn provider_types(&self) -> Vec<RecipeProviderTypeInfo> {
        let mut seen: std::collections::BTreeMap<String, RecipeProviderTypeInfo> =
            std::collections::BTreeMap::new();
        for factory in &self.factories {
            for info in factory.provider_types() {
                seen.entry(info.provider_type.clone()).or_insert(info);
            }
        }
        seen.into_values().collect()
    }

    fn create(
        &self,
        entry: &RecipeProviderEntry,
    ) -> Result<Arc<dyn AsyncRecipeProvider<E>>, Error> {
        match self.declaring(&entry.provider_type) {
            Some((factory, info)) => match info.unavailability_error(0) {
                Some(error) => Err(error),
                None => factory.create(entry),
            },
            None => Err(unknown_recipe_provider_error(
                entry,
                None,
                &self.provider_types(),
            )),
        }
    }
}

/// The configuration error for an entry type no factory declares, listing the types that exist.
pub fn unknown_recipe_provider_error(
    entry: &RecipeProviderEntry,
    position: Option<usize>,
    known: &[RecipeProviderTypeInfo],
) -> Error {
    let available: Vec<&str> = known
        .iter()
        .filter(|info| info.is_available())
        .map(|info| info.provider_type.as_str())
        .collect();
    let at = match position {
        Some(position) => format!(" (entry {})", position),
        None => String::new(),
    };
    Error::configuration_error(format!(
        "Unknown recipe provider '{}'{}. Known recipe providers: {}.",
        entry.provider_type,
        at,
        if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        }
    ))
}

/// The entry types `liquers-core` implements: `recipes_yaml`, the [`DefaultRecipeProvider`].
pub fn core_recipe_provider_factory<E: Environment>() -> RecipeProviderTypeMap<E> {
    RecipeProviderTypeMap::new().with_provider_type(
        RecipeProviderTypeInfo::new("recipes_yaml")
            .with_label("recipes.yaml")
            .with_doc(
                "Recipes read from each folder's recipes.yaml through the environment's store.",
            ),
        Box::new(|_entry| {
            Ok(Arc::new(DefaultRecipeProvider::new()) as Arc<dyn AsyncRecipeProvider<E>>)
        }),
    )
}

/// Resolves a configured `recipes:` value into the environment's chain.
///
/// [`RecipesConfig::KindDefault`] and every entry of type [`DEFAULT_RECIPES_ENTRY`] expand to
/// `default_list`; an entry listed twice, type and arguments alike, is a configuration error; each
/// entry is built through `factory`. A member is named by its type when the type occurs once in
/// the chain, and `type#position` (position from 0) when it repeats with different arguments. This is the single definition of an environment's chain:
/// the builder, the environment's own setters and any validation tool call it.
pub fn resolve_recipes<E: Environment>(
    recipes: &RecipesConfig,
    default_list: &[RecipeProviderEntry],
    factory: &ChainedRecipeProviderFactory<E>,
) -> Result<RecipeProviderChain<E>, Error> {
    let entries = expand_recipes(recipes, default_list)?;
    let mut members = Vec::with_capacity(entries.len());
    for (position, entry) in entries.iter().enumerate() {
        let repeated = entries
            .iter()
            .filter(|other| other.provider_type == entry.provider_type)
            .count()
            > 1;
        let name = if repeated {
            format!("{}#{position}", entry.provider_type)
        } else {
            entry.provider_type.clone()
        };
        members.push((name, factory.create_at(entry, position)?));
    }
    Ok(RecipeProviderChain::named(members))
}

/// The entries `recipes` names after splicing in `default_list`, refusing an entry listed twice.
///
/// One type may occur several times with different arguments (one provider type making PNG from
/// SVG and another entry of it making JPG); only an identical entry is refused.
pub fn expand_recipes(
    recipes: &RecipesConfig,
    default_list: &[RecipeProviderEntry],
) -> Result<Vec<RecipeProviderEntry>, Error> {
    let listed: Vec<RecipeProviderEntry> = match recipes {
        RecipesConfig::KindDefault => default_list.to_vec(),
        RecipesConfig::Chain(entries) => entries.clone(),
    };
    let mut expanded = Vec::with_capacity(listed.len());
    for entry in listed {
        if entry.provider_type == DEFAULT_RECIPES_ENTRY {
            expanded.extend(default_list.iter().cloned());
        } else {
            expanded.push(entry);
        }
    }
    for (position, entry) in expanded.iter().enumerate() {
        if expanded[..position].contains(entry) {
            let shown = serde_json::to_string(entry).unwrap_or_else(|_| entry.provider_type.clone());
            return Err(Error::configuration_error(format!(
                "Recipe provider entry {shown} is listed more than once in the recipe provider chain"
            )));
        }
    }
    Ok(expanded)
}

/// A recipe provider standing in for a chain that could not be resolved: every lookup fails with
/// the resolution error.
///
/// Installed by the infallible keyword setters
/// ([`crate::context::GenericEnvironment::with_recipe_provider_choice`]) when a kind's own default
/// list does not resolve, so the failure surfaces on use rather than as a panic.
pub struct UnresolvedRecipeProvider {
    error: Error,
}

impl UnresolvedRecipeProvider {
    pub fn new(error: Error) -> Self {
        UnresolvedRecipeProvider { error }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<E: Environment> AsyncRecipeProvider<E> for UnresolvedRecipeProvider {
    async fn has_recipes(&self, _key: &Key, _envref: EnvRef<E>) -> Result<bool, Error> {
        Err(self.error.clone())
    }

    async fn assets_with_recipes(
        &self,
        _key: &Key,
        _envref: EnvRef<E>,
    ) -> Result<Vec<ResourceName>, Error> {
        Err(self.error.clone())
    }

    async fn recipe_plan(&self, _key: &Key, _envref: EnvRef<E>) -> Result<Plan, Error> {
        Err(self.error.clone())
    }

    async fn recipe(&self, _key: &Key, _envref: EnvRef<E>) -> Result<Recipe, Error> {
        Err(self.error.clone())
    }

    async fn recipe_opt(&self, _key: &Key, _envref: EnvRef<E>) -> Result<Option<Recipe>, Error> {
        Err(self.error.clone())
    }

    async fn contains(&self, _key: &Key, _envref: EnvRef<E>) -> Result<bool, Error> {
        Err(self.error.clone())
    }

    async fn get_asset_info(&self, _key: &Key, _envref: EnvRef<E>) -> Result<AssetInfo, Error> {
        Err(self.error.clone())
    }
}

/// A recipe provider that consults several providers.
///
/// This is how a folder ends up served by more than one source of recipes without either
/// provider having to know about the other (`NO-RECIPE-PROVIDER-CHAIN`). The record-stream
/// project needed exactly this: a folder's ordinary `recipes.yaml` recipes have to sit beside
/// chunk recipes synthesized from a manifest, and neither `DefaultRecipeProvider` nor a
/// generative provider can be replaced by the other without losing what it serves.
///
/// Every environment's recipe provider is a chain, configured as a list by
/// [`RecipesConfig`] and built by [`resolve_recipes`] (`specs/design/recipe-provider-chain-config/`).
///
/// # Chain behaviour
///
/// A key is owned by the one member that has a recipe for it, whatever the order of the list.
/// Every member is asked, so two rules are independent of order too: an error from any member
/// fails the lookup, and two members having a recipe for the same key is a configuration error
/// naming both. A recipe provider should therefore answer "no recipe" for a key it does not own,
/// and fail only when something is substantially wrong.
///
/// | Method | Behaviour |
/// |---|---|
/// | [`recipe_opt`](AsyncRecipeProvider::recipe_opt), [`can_make`](AsyncRecipeProvider::can_make) | the owner's answer; an error from any member, or two owners, fails |
/// | [`recipe`](AsyncRecipeProvider::recipe), [`recipe_plan`](AsyncRecipeProvider::recipe_plan), [`get_asset_info`](AsyncRecipeProvider::get_asset_info) | delegated to the owner; when there is none, the same not-found error [`DefaultRecipeProvider`] returns for a missing key |
/// | [`contains`](AsyncRecipeProvider::contains) | `true` if any member's `contains` is |
/// | [`has_recipes`](AsyncRecipeProvider::has_recipes) | `true` if any member's is |
/// | [`assets_with_recipes`](AsyncRecipeProvider::assets_with_recipes) | the union, in member order, without duplicates |
///
/// Members are named — by their entry type when the chain comes from a configuration, by
/// position (`#0`, `#1`, …) when built with [`RecipeProviderChain::new`] — so errors can say
/// which provider failed or which two clash.
pub struct RecipeProviderChain<E: Environment> {
    providers: Vec<(String, Arc<dyn AsyncRecipeProvider<E>>)>,
}

impl<E: Environment> RecipeProviderChain<E> {
    /// Builds a chain from providers in list order, naming them by position.
    pub fn new(providers: Vec<Arc<dyn AsyncRecipeProvider<E>>>) -> Self {
        RecipeProviderChain {
            providers: providers
                .into_iter()
                .enumerate()
                .map(|(position, provider)| (format!("#{}", position), provider))
                .collect(),
        }
    }

    /// Builds a chain from named providers in list order.
    pub fn named(providers: Vec<(String, Arc<dyn AsyncRecipeProvider<E>>)>) -> Self {
        RecipeProviderChain { providers }
    }

    /// Appends a provider after every provider already in the chain, named by its position.
    pub fn push(&mut self, provider: Arc<dyn AsyncRecipeProvider<E>>) {
        let name = format!("#{}", self.providers.len());
        self.providers.push((name, provider));
    }

    /// Appends a named provider.
    pub fn push_named(&mut self, name: String, provider: Arc<dyn AsyncRecipeProvider<E>>) {
        self.providers.push((name, provider));
    }

    /// The members' names, in list order.
    pub fn names(&self) -> Vec<String> {
        self.providers
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The number of members.
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Whether the chain has no members, and so resolves no recipes.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// The member that owns `key`, with its recipe. Asks every member: an error from any of them
    /// fails, and a second owner is a configuration error naming both.
    async fn owner_of(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<Option<(usize, Recipe)>, Error> {
        let mut owner: Option<(usize, Recipe)> = None;
        for (index, (name, provider)) in self.providers.iter().enumerate() {
            if let Some(recipe) = provider.recipe_opt(key, envref.clone()).await? {
                match &owner {
                    Some((first, _)) => {
                        return Err(Error::configuration_error(format!(
                            "Key {} has a recipe from two recipe providers, '{}' and '{}'; \
                             a key may be defined by only one",
                            key, self.providers[*first].0, name
                        ))
                        .with_key(key));
                    }
                    None => owner = Some((index, recipe)),
                }
            }
        }
        Ok(owner)
    }

    /// The error reported when no provider in the chain has a recipe for `key`, mirroring
    /// [`DefaultRecipeProvider`]'s wording for the same situation.
    fn no_recipe_error(key: &Key) -> Error {
        Error::general_error(format!("No recipe found for key {}", key)).with_key(key)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl<E: Environment> AsyncRecipeProvider<E> for RecipeProviderChain<E> {
    async fn has_recipes(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        for (_, provider) in &self.providers {
            if provider.has_recipes(key, envref.clone()).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn assets_with_recipes(
        &self,
        key: &Key,
        envref: EnvRef<E>,
    ) -> Result<Vec<ResourceName>, Error> {
        let mut seen: std::collections::HashSet<ResourceName> = std::collections::HashSet::new();
        let mut assets = Vec::new();
        for (_, provider) in &self.providers {
            for name in provider.assets_with_recipes(key, envref.clone()).await? {
                if seen.insert(name.clone()) {
                    assets.push(name);
                }
            }
        }
        Ok(assets)
    }

    async fn recipe_plan(&self, key: &Key, envref: EnvRef<E>) -> Result<Plan, Error> {
        match self.owner_of(key, envref.clone()).await? {
            Some((index, _)) => self.providers[index].1.recipe_plan(key, envref).await,
            None => Err(Self::no_recipe_error(key)),
        }
    }

    async fn recipe(&self, key: &Key, envref: EnvRef<E>) -> Result<Recipe, Error> {
        match self.owner_of(key, envref.clone()).await? {
            Some((index, _)) => self.providers[index].1.recipe(key, envref).await,
            None => Err(Self::no_recipe_error(key)),
        }
    }

    async fn recipe_opt(&self, key: &Key, envref: EnvRef<E>) -> Result<Option<Recipe>, Error> {
        Ok(self.owner_of(key, envref).await?.map(|(_, recipe)| recipe))
    }

    async fn contains(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        for (_, provider) in &self.providers {
            if provider.contains(key, envref.clone()).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn can_make(&self, key: &Key, envref: EnvRef<E>) -> Result<bool, Error> {
        Ok(self.owner_of(key, envref).await?.is_some())
    }

    async fn directory_changed(&self, dir: &Key) {
        for (_, provider) in &self.providers {
            provider.directory_changed(dir).await;
        }
    }

    async fn get_asset_info(&self, key: &Key, envref: EnvRef<E>) -> Result<AssetInfo, Error> {
        match self.owner_of(key, envref.clone()).await? {
            Some((index, _)) => self.providers[index].1.get_asset_info(key, envref).await,
            None => Err(Self::no_recipe_error(key)),
        }
    }
}

/// An override value converted to its argument's type: a value, or a link (an enum alias whose
/// alternative is a query). The note, when present, becomes a planning warning.
pub(crate) enum ConvertedOverride {
    Value(Value, Option<String>),
    Link(Query, Option<String>),
    Pipeline(crate::pipeline::Pipeline, Option<String>),
}

fn not_in_last_action(what: &str, name: &str, query: &Query) -> Error {
    Error::from_error(
        ErrorType::ParameterError,
        format!("{what} '{name}' is not an argument of the last action"),
    )
    .with_query(query)
}

/// The argument an override may name: declared by the command the query named for its last
/// action, and not injected.
fn overridable_argument<'a>(
    command: Option<&'a CommandMetadata>,
    name: &str,
    query: &Query,
) -> Result<&'a ArgumentInfo, Error> {
    let Some(command) = command else {
        return Err(Error::from_error(
            ErrorType::ParameterError,
            format!("Argument '{name}' cannot be set: the query has no known last action"),
        )
        .with_query(query));
    };
    match command.arguments.iter().find(|a| a.name == name) {
        Some(arg) if arg.injected => Err(Error::from_error(
            ErrorType::ParameterError,
            format!(
                "Argument '{name}' of '{}' is injected and cannot be set",
                command.name
            ),
        )
        .with_query(query)),
        Some(arg) => Ok(arg),
        None => Err(not_in_last_action("Argument", name, query)),
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn argument_type_name(argument_type: &ArgumentType) -> String {
    match argument_type {
        ArgumentType::String => "string".to_string(),
        ArgumentType::Integer => "int".to_string(),
        ArgumentType::IntegerOption => "int_opt".to_string(),
        ArgumentType::Float => "float".to_string(),
        ArgumentType::FloatOption => "float_opt".to_string(),
        ArgumentType::Boolean => "bool".to_string(),
        ArgumentType::BooleanOption => "bool_opt".to_string(),
        ArgumentType::Enum(e) => format!("enum {}", e.name),
        ArgumentType::GlobalEnum(name) => format!("enum {name}"),
        ArgumentType::Any => "any".to_string(),
        ArgumentType::None => "none".to_string(),
        ArgumentType::Node(n) => format!("node .{}", n.extension),
    }
}

/// Converts an override to its argument's type (`design/axum-query-named-arguments/`, Phase 2
/// table). A variadic argument converts element-wise; a scalar stays a scalar (one element).
///
/// A shaped variadic argument ([`VariadicShape`]) always converts to the flat array of its
/// parameters, which is what the plan stores:
///
/// | Shape | Accepted | Becomes |
/// |---|---|---|
/// | `tuples` | a flat array, or an array of arrays of the tuple's size | the flat array, each position converted to its component type |
/// | `map` | an object, or a flat array of key and value pairs | `[key, value, …]`, values converted to the argument type; a key given twice is refused |
/// | `json` | any JSON value without a container inside a container | one element holding the value |
pub(crate) fn convert_override(arg: &ArgumentInfo, value: &Value) -> Result<ConvertedOverride, Error> {
    if arg.multiple {
        let refuse = |expected: &str, reason: &str| {
            Error::conversion_error_with_message(
                value,
                expected,
                &format!("argument '{}': {}", arg.name, reason),
            )
        };
        match &arg.shape {
            VariadicShape::List => {
                if let Value::Array(elements) = value {
                    return convert_elements(arg, elements, std::slice::from_ref(&arg.argument_type));
                }
            }
            VariadicShape::Tuples(components) => {
                let arity = components.len().max(1);
                let expected = format!("tuples of {arity}");
                let Value::Array(entries) = value else {
                    return Err(refuse(&expected, &format!("an array expected ({} given)", json_kind(value))));
                };
                let nested = entries.iter().filter(|e| e.is_array()).count();
                let flat: Vec<Value> = if nested == 0 {
                    entries.clone()
                } else if nested == entries.len() {
                    let mut flat = Vec::with_capacity(entries.len() * arity);
                    for entry in entries {
                        let group = entry.as_array().map(Vec::as_slice).unwrap_or(&[]);
                        if group.len() != arity {
                            return Err(refuse(
                                &expected,
                                &format!("the element {entry} has {} values", group.len()),
                            ));
                        }
                        flat.extend(group.iter().cloned());
                    }
                    flat
                } else {
                    return Err(refuse(&expected, "either every entry is an array or none is"));
                };
                if flat.len() % arity != 0 {
                    return Err(refuse(
                        &expected,
                        &format!("{} values do not make elements of {arity}", flat.len()),
                    ));
                }
                return convert_elements(arg, &flat, components);
            }
            VariadicShape::Map => {
                let flat: Vec<Value> = match value {
                    Value::Object(entries) => entries
                        .iter()
                        .flat_map(|(key, entry)| [Value::String(key.clone()), entry.clone()])
                        .collect(),
                    Value::Array(entries) if entries.len() % 2 == 0 => entries.clone(),
                    Value::Array(_) => {
                        return Err(refuse("key and value pairs", "the last key has no value"))
                    }
                    Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
                        return Err(refuse(
                            "key and value pairs",
                            &format!("an object or an array of pairs expected ({} given)", json_kind(value)),
                        ))
                    }
                };
                let converted =
                    convert_elements(arg, &flat, &[ArgumentType::String, arg.argument_type.clone()])?;
                if let ConvertedOverride::Value(Value::Array(elements), _) = &converted {
                    let mut seen: Vec<&Value> = Vec::new();
                    for key in elements.iter().step_by(2) {
                        if seen.contains(&key) {
                            return Err(refuse("key and value pairs", &format!("the key {key} is given twice")));
                        }
                        seen.push(key);
                    }
                }
                return Ok(converted);
            }
            VariadicShape::Json => {
                let is_container = |v: &Value| v.is_array() || v.is_object();
                let nested = match value {
                    Value::Array(entries) => entries.iter().any(is_container),
                    Value::Object(entries) => entries.values().any(is_container),
                    Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
                };
                if nested {
                    return Err(refuse("a JSON value", "a list or an object inside another is not supported"));
                }
                return Ok(ConvertedOverride::Value(Value::Array(vec![value.clone()]), None));
            }
        }
    }
    convert_scalar(arg, value)
}

/// Converts the flat parameters of a variadic override, position `j` to `types[j % types.len()]`.
fn convert_elements(
    arg: &ArgumentInfo,
    elements: &[Value],
    types: &[ArgumentType],
) -> Result<ConvertedOverride, Error> {
    let mut element_arg = arg.clone();
    element_arg.multiple = false;
    element_arg.shape = VariadicShape::List;
    let mut converted = Vec::with_capacity(elements.len());
    let mut notes = Vec::new();
    for (j, element) in elements.iter().enumerate() {
        if let Some(argument_type) = types.get(j % types.len().max(1)) {
            element_arg.argument_type = argument_type.clone();
        }
        let (v, note) = convert_scalar(&element_arg, element)?.into_value(&element_arg)?;
        converted.push(v);
        notes.extend(note);
    }
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    Ok(ConvertedOverride::Value(Value::Array(converted), note))
}

impl ConvertedOverride {
    /// Inside a variadic list only values are supported; a link alias there is refused.
    fn into_value(self, arg: &ArgumentInfo) -> Result<(Value, Option<String>), Error> {
        match self {
            ConvertedOverride::Value(v, note) => Ok((v, note)),
            ConvertedOverride::Link(link, _) => Err(Error::conversion_error_with_message(
                link.encode(),
                argument_type_name(&arg.argument_type),
                &format!("argument '{}': a link alias inside a variadic override", arg.name),
            )),
            ConvertedOverride::Pipeline(_, _) => Err(Error::conversion_error_with_message(
                "pipeline",
                argument_type_name(&arg.argument_type),
                &format!("argument '{}': a pipeline alias inside a variadic override", arg.name),
            )),
        }
    }
}

pub(crate) fn convert_scalar(arg: &ArgumentInfo, value: &Value) -> Result<ConvertedOverride, Error> {
    let expected = argument_type_name(&arg.argument_type);
    let refuse = || {
        Error::conversion_error_with_message(
            value,
            &expected,
            &format!("argument '{}' ({} given)", arg.name, json_kind(value)),
        )
    };
    let converted = |v: Value| {
        let note = format!(
            "Argument '{}': {} {} converted to {} {}",
            arg.name,
            json_kind(value),
            value,
            expected,
            v
        );
        Ok(ConvertedOverride::Value(v, Some(note)))
    };
    // Text converts exactly as a path parameter would.
    let from_text = |s: &str| -> Result<Value, Error> {
        ParameterValue::from_string(arg, s, &Position::unknown())
            .ok()
            .and_then(|p| p.value())
            .ok_or_else(refuse)
    };
    match &arg.argument_type {
        ArgumentType::String => match value {
            Value::String(_) => Ok(ConvertedOverride::Value(value.clone(), None)),
            Value::Number(n) => converted(Value::String(n.to_string())),
            Value::Bool(b) => converted(Value::String(b.to_string())),
            Value::Null | Value::Array(_) | Value::Object(_) => Err(refuse()),
        },
        ArgumentType::Integer | ArgumentType::IntegerOption => match value {
            Value::Number(n) if n.as_i64().is_some() => {
                Ok(ConvertedOverride::Value(value.clone(), None))
            }
            Value::Number(n) => match n.as_f64() {
                Some(x) if x.fract() == 0.0 && x.abs() < 9.0e15 => {
                    converted(Value::from(x as i64))
                }
                Some(_) | None => Err(refuse()),
            },
            Value::String(s) => converted(from_text(s)?),
            Value::Null if arg.argument_type == ArgumentType::IntegerOption => {
                Ok(ConvertedOverride::Value(Value::Null, None))
            }
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => Err(refuse()),
        },
        ArgumentType::Float | ArgumentType::FloatOption => match value {
            Value::Number(_) => Ok(ConvertedOverride::Value(value.clone(), None)),
            Value::String(s) => converted(from_text(s)?),
            Value::Null if arg.argument_type == ArgumentType::FloatOption => {
                Ok(ConvertedOverride::Value(Value::Null, None))
            }
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => Err(refuse()),
        },
        ArgumentType::Boolean | ArgumentType::BooleanOption => match value {
            Value::Bool(_) => Ok(ConvertedOverride::Value(value.clone(), None)),
            Value::String(s) => converted(from_text(s)?),
            Value::Null if arg.argument_type == ArgumentType::BooleanOption => {
                Ok(ConvertedOverride::Value(Value::Null, None))
            }
            Value::Null | Value::Number(_) | Value::Array(_) | Value::Object(_) => Err(refuse()),
        },
        ArgumentType::Enum(e) => match value {
            Value::String(s) => match e.expand_alias(s) {
                CommandParameterValue::Value(v) if &v == value => {
                    Ok(ConvertedOverride::Value(v, None))
                }
                CommandParameterValue::Value(v) => converted(v),
                CommandParameterValue::Query(q) => {
                    let note = format!(
                        "Argument '{}': enum alias '{}' expanded to the link {}",
                        arg.name,
                        s,
                        q.encode()
                    );
                    Ok(ConvertedOverride::Link(q, Some(note)))
                }
                CommandParameterValue::Pipeline(p) => {
                    let note = format!(
                        "Argument '{}': enum alias '{}' expanded to a pipeline",
                        arg.name, s
                    );
                    Ok(ConvertedOverride::Pipeline(p, Some(note)))
                }
                CommandParameterValue::None => Ok(ConvertedOverride::Value(value.clone(), None)),
            },
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
                Ok(ConvertedOverride::Value(value.clone(), None))
            }
        },
        ArgumentType::Node(n) => match value {
            Value::String(s) => {
                let link = n.link(s)?;
                let note = format!(
                    "Argument '{}': node '{}' expanded to the link {}",
                    arg.name,
                    s,
                    link.encode()
                );
                Ok(ConvertedOverride::Link(link, Some(note)))
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
                Err(refuse())
            }
        },
        ArgumentType::GlobalEnum(_) | ArgumentType::Any | ArgumentType::None => {
            Ok(ConvertedOverride::Value(value.clone(), None))
        }
    }
}

/// The version of a key's recipe: a content hash of the recipe, so that editing the recipe gives
/// its `-R-recipe/<key>` dependency key a new version and expires what was computed from it
/// (`specs/design/recipe-dependency-versions/`).
///
/// Every declared field counts, `title` and `description` included, so a stored value never
/// keeps a title its recipe no longer declares. The two fields a provider derives
/// (`has_circular_dependencies`, `circular_dependency_key`) are left out: they describe a
/// validation, not the recipe. The recipe is serialized to JSON and every object's keys are
/// sorted before hashing, because `arguments` and `links` are `HashMap`s whose iteration order
/// is not stable. `None` (no recipe, e.g. a removed one) hashes JSON `null`, a version no recipe
/// has, so removing a recipe is a change like any edit.
pub(crate) fn recipe_version(recipe: Option<&Recipe>) -> crate::metadata::Version {
    fn canonical(value: Value) -> Value {
        match value {
            Value::Object(map) => {
                let sorted: std::collections::BTreeMap<String, Value> =
                    map.into_iter().map(|(k, v)| (k, canonical(v))).collect();
                let mut out = serde_json::Map::new();
                for (k, v) in sorted {
                    out.insert(k, v);
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => value,
        }
    }
    let json = match recipe {
        None => Value::Null,
        Some(recipe) => match serde_json::to_value(recipe) {
            Ok(Value::Object(mut map)) => {
                map.remove("has_circular_dependencies");
                map.remove("circular_dependency_key");
                canonical(Value::Object(map))
            }
            Ok(other) => canonical(other),
            // Not expected: every field serializes. A recipe that cannot be hashed gets a
            // fresh version, so it is treated as changed rather than silently as unchanged.
            Err(_) => return crate::metadata::Version::new_unique(),
        },
    };
    // `to_string` of a `Value` writes objects in their map order, which `canonical` fixed.
    let text = serde_json::to_string(&json).unwrap_or_default();
    crate::metadata::Version::from_content(text.as_bytes())
}

#[cfg(test)]
mod test {
    use crate::{
        command_metadata::{ArgumentInfo, CommandMetadata, CommandMetadataRegistry},
        error::ErrorType,
        parse::parse_key,
        plan::{ParameterValue, Plan, Step},
        query::{Key, QuerySource},
    };

    use super::RecipeList;

    /// Phase 3 test 20 (AC-8): a query with no filename declares no data format — neither from
    /// `Recipe::data_format` nor in the asset information projected from the recipe — so the
    /// value's own default applies. A filename still declares its extension.
    /// See `specs/design/plan-step-state-metadata/`.
    #[test]
    fn data_format_is_absent_without_a_filename() -> Result<(), crate::error::Error> {
        let unnamed = super::Recipe::new("a/b".to_string(), String::new(), String::new())?;
        assert_eq!(unnamed.data_format()?, None);
        assert_eq!(unnamed.get_asset_info()?.data_format, None);

        let named = super::Recipe::new("a/b/out.csv".to_string(), String::new(), String::new())?;
        assert_eq!(named.data_format()?.as_deref(), Some("csv"));
        assert_eq!(named.get_asset_info()?.data_format.as_deref(), Some("csv"));
        Ok(())
    }

    /// A `.node` recipe declares no data format, so its value is written in the value's default
    /// format (`issues/NODE-RECIPE-DECLARES-THE-NODE-FORMAT.md`).
    #[test]
    fn node_recipe_declares_no_data_format() -> Result<(), crate::error::Error> {
        let node = super::Recipe::new("a/b/1.node".to_string(), String::new(), String::new())?;
        assert_eq!(node.extension()?.as_deref(), Some("node"));
        assert_eq!(node.data_format()?, None);
        assert_eq!(node.get_asset_info()?.data_format, None);
        Ok(())
    }

    /// Phase 3 test 21 (AC-8): a keyed asset whose recipe query has no filename takes its format
    /// from the key's filename, which `AssetInfo::with_key` seeds only while no format is declared.
    #[tokio::test]
    async fn keyed_asset_takes_its_format_from_the_key() -> Result<(), crate::error::Error> {
        use crate::assets::AssetData;
        use crate::context::{Environment, SimpleEnvironment};
        use crate::state::State;
        use crate::value::Value;

        let envref = SimpleEnvironment::<Value>::new().to_ref();
        let recipe = super::Recipe::new("a/b".to_string(), String::new(), String::new())?;
        let key = parse_key("data/report.csv")?;
        let asset = AssetData::new_ext(1, recipe, State::new(), Some(key), envref).to_ref();
        let metadata = asset.get_metadata().await?;
        assert_eq!(metadata.get_data_format(), "csv");
        Ok(())
    }

    #[test]
    fn empty_recipe() {
        let recipe = super::Recipe::new(
            "".to_string(),
            "title".to_string(),
            "description".to_string(),
        )
        .unwrap();
        assert_eq!(recipe.query, "".to_string());
        assert_eq!(recipe.title, "title".to_string());
        assert_eq!(recipe.description, "description".to_string());
        assert_eq!(recipe.arguments.len(), 0);
        assert_eq!(recipe.links.len(), 0);
        let plan = recipe
            .to_plan(&super::CommandMetadataRegistry::new())
            .unwrap();
        eprintln!("plan: {:?}", &plan);
        eprintln!("");
        eprintln!("plan.yaml:\n{}", serde_yaml::to_string(&plan).unwrap());
        eprintln!("");
    }
    /// A recipe must be able to override a variadic argument.
    ///
    /// Before `MultipleParameters` carried its argument name, `ParameterValue::name()` returned
    /// `None` for it, so `override_value` / `override_link` could not find the slot and `to_plan`
    /// failed with "Argument columns not found in last action". Reported by Codex review on
    /// PR #38; see specs/design/variadic-arguments-declaration/.
    #[test]
    fn recipe_overrides_a_variadic_argument() {
        let mut cr = CommandMetadataRegistry::new();
        cr.add_command(
            CommandMetadata::new("select_columns")
                .with_argument(ArgumentInfo::string_argument("columns").set_multiple()),
        );

        let recipe = super::Recipe::new(
            "select_columns".to_string(),
            "title".to_string(),
            "description".to_string(),
        )
        .unwrap()
        .with_argument("columns".to_string(), serde_json::json!(["a", "b"]));

        let plan = recipe
            .to_plan(&cr)
            .expect("a recipe override must reach a variadic argument");

        let Some(Step::Action { parameters, .. }) = plan.steps.last() else {
            panic!("expected an action step");
        };
        let ParameterValue::MultipleParameters(name, elements) = &parameters.0[0] else {
            panic!(
                "an applied override must stay a parameter list: {:?}",
                parameters.0[0]
            );
        };
        assert_eq!(name, "columns");
        assert_eq!(elements.len(), 2, "one element per array entry");
        assert_eq!(elements[0].value(), Some(serde_json::json!("a")));
        assert_eq!(elements[1].value(), Some(serde_json::json!("b")));
    }

    fn shaped_override(shape: crate::command_metadata::VariadicShape, argument_type: crate::command_metadata::ArgumentType, value: serde_json::Value) -> Result<Vec<serde_json::Value>, crate::error::Error> {
        let mut cr = CommandMetadataRegistry::new();
        let mut arg = ArgumentInfo::any_argument("xs").set_multiple().with_shape(shape);
        arg.argument_type = argument_type;
        cr.add_command(CommandMetadata::new("shaped").with_argument(arg));
        let recipe = super::Recipe::new("shaped".to_string(), String::new(), String::new())?
            .with_argument("xs".to_string(), value);
        let plan = recipe.to_plan(&cr)?;
        let Some(Step::Action { parameters, .. }) = plan.steps.last() else {
            panic!("expected an action step");
        };
        let elements = parameters.0[0].multiple().expect("a parameter list");
        Ok(elements.iter().filter_map(|e| e.value()).collect())
    }

    /// AC-7 - an override of a shaped variadic argument becomes its flat parameter list.
    #[test]
    fn shaped_variadic_override_accepts_flat_nested_and_object() -> Result<(), crate::error::Error> {
        use crate::command_metadata::{ArgumentType, VariadicShape};
        use serde_json::json;
        let pairs = || VariadicShape::Tuples(vec![ArgumentType::String, ArgumentType::Integer]);
        let flat = vec![json!("a"), json!(1), json!("b"), json!(2)];
        assert_eq!(shaped_override(pairs(), ArgumentType::Any, json!([["a", 1], ["b", 2]]))?, flat);
        assert_eq!(shaped_override(pairs(), ArgumentType::Any, json!(["a", 1, "b", "2"]))?, flat);
        assert!(shaped_override(pairs(), ArgumentType::Any, json!(["a", 1, "b"])).is_err());
        assert!(shaped_override(pairs(), ArgumentType::Any, json!([["a", 1], "b", 2])).is_err());
        assert!(shaped_override(pairs(), ArgumentType::Any, json!([["a", 1, 2]])).is_err());
        assert!(shaped_override(pairs(), ArgumentType::Any, json!(["a", "x"])).is_err());

        assert_eq!(
            shaped_override(VariadicShape::Map, ArgumentType::Integer, json!({"row": 0, "col": "8"}))?,
            vec![json!("col"), json!(8), json!("row"), json!(0)]
        );
        assert_eq!(
            shaped_override(VariadicShape::Map, ArgumentType::Any, json!(["row", 0, 1, "a"]))?,
            vec![json!("row"), json!(0), json!("1"), json!("a")]
        );
        assert!(shaped_override(VariadicShape::Map, ArgumentType::Any, json!(["row", 0, "row", 1])).is_err());
        assert!(shaped_override(VariadicShape::Map, ArgumentType::Any, json!(["row"])).is_err());
        assert!(shaped_override(VariadicShape::Map, ArgumentType::Any, json!(3)).is_err());

        // A JSON value stays one element, so a list is not mistaken for pairs.
        for value in [json!(null), json!(8), json!("a"), json!([1, "a"]), json!({"row": 0}), json!([])] {
            assert_eq!(shaped_override(VariadicShape::Json, ArgumentType::Any, value.clone())?, vec![value]);
        }
        assert!(shaped_override(VariadicShape::Json, ArgumentType::Any, json!({"a": [1]})).is_err());
        assert!(shaped_override(VariadicShape::Json, ArgumentType::Any, json!([[1]])).is_err());
        Ok(())
    }

    /// The same, for a link override.
    #[test]
    fn recipe_link_overrides_a_variadic_argument() {
        let mut cr = CommandMetadataRegistry::new();
        cr.add_command(
            CommandMetadata::new("select_columns")
                .with_argument(ArgumentInfo::string_argument("columns").set_multiple()),
        );

        let recipe = super::Recipe::new(
            "select_columns".to_string(),
            "title".to_string(),
            "description".to_string(),
        )
        .unwrap()
        .with_link("columns".to_string(), "-R/config/cols.json".to_string());

        let plan = recipe
            .to_plan(&cr)
            .expect("a recipe link override must reach a variadic argument");

        let Some(Step::Action { parameters, .. }) = plan.steps.last() else {
            panic!("expected an action step");
        };
        let ParameterValue::MultipleParameters(name, elements) = &parameters.0[0] else {
            panic!("an applied link override must stay a parameter list");
        };
        assert_eq!(name, "columns");
        assert_eq!(elements.len(), 1);
        assert!(
            elements[0].link().is_some(),
            "the element must hold the link"
        );
    }

    #[test]
    fn recipe_with_parameter() {
        let mut cr = CommandMetadataRegistry::new();
        cr.add_command(CommandMetadata::new("a").with_argument(ArgumentInfo::any_argument("b")));
        let recipe = super::Recipe::new(
            "a".to_string(),
            "title".to_string(),
            "description".to_string(),
        )
        .unwrap()
        .with_argument("b".to_string(), serde_json::json!("c"));
        let plan = recipe.to_plan(&cr).unwrap();
        eprintln!("plan.yaml:\n{}", serde_yaml::to_string(&plan).unwrap());
        eprintln!("");
        assert!(plan.len() == 1);
        if let Step::Action {
            action_name,
            parameters,
            ..
        } = &plan[0]
        {
            assert!(action_name == "a");
            assert!(parameters.0.len() == 1);
            if let ParameterValue::OverrideValue(name, value) = &parameters.0[0] {
                assert!(name == "b");
                assert!(value == &serde_json::json!("c"));
            } else {
                assert!(false);
            }
        } else {
            assert!(false);
        }
    }

    #[test]
    fn recipe_to_plan_preserves_programmatic_cwd() -> Result<(), Box<dyn std::error::Error>> {
        let mut cmr = CommandMetadataRegistry::new();
        cmr.add_command(&CommandMetadata::new("identity"));

        let mut recipe = super::Recipe::new(
            "-R-stored/./input.txt/-/identity/result.txt".to_owned(),
            "Relative input".to_owned(),
            "Read input relative to the recipe folder".to_owned(),
        )?;
        recipe.cwd = Some("programmatic".to_owned());

        let plan = recipe.to_plan(&cmr)?;
        let Some(Step::SetCwd(cwd)) = plan.steps.first() else {
            panic!(
                "expected a recipe SetCwd prefix, got {:?}",
                plan.steps.first()
            );
        };
        assert_eq!(cwd.encode(), "programmatic");
        let Some(Step::GetResource(key)) = plan.steps.get(1) else {
            panic!(
                "expected a source-relative GetResource after the prefix, got {:?}",
                plan.steps.get(1)
            );
        };
        assert_eq!(key.encode(), "./input.txt");
        assert_eq!(
            plan.steps
                .iter()
                .filter(|step| matches!(step, Step::SetCwd(_)))
                .count(),
            1
        );
        assert_eq!(
            plan.init_steps
                .iter()
                .filter(|step| matches!(step, Step::Info(message) if message == "Recipe set CWD to 'programmatic'"))
                .count(),
            1
        );
        assert_eq!(
            plan.query.encode(),
            "-R-stored/./input.txt/-/identity/result.txt"
        );

        let keyed_plan = recipe.to_plan_for_key(&cmr, &parse_key("programmatic/result.txt")?)?;
        assert!(matches!(
            keyed_plan.steps.first(),
            Some(Step::SetCwd(cwd)) if cwd.encode() == "programmatic"
        ));
        assert!(matches!(
            keyed_plan.steps.get(1),
            Some(Step::GetResource(key)) if key.encode() == "./input.txt"
        ));
        Ok(())
    }

    #[test]
    fn recipe_prefix_info_is_exactly_once_and_precedes_query_steps(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut cmr = CommandMetadataRegistry::new();
        cmr.add_command(
            CommandMetadata::new("action").with_argument(ArgumentInfo::any_argument("use_link")),
        );

        let mut recipe = super::Recipe::new(
            "-R-cwd/../c/-/action-~X~-R/./hello.txt~E".to_owned(),
            "Ordered CWD".to_owned(),
            "Resolve an explicit CWD before a linked query".to_owned(),
        )?;
        recipe.cwd = Some("a/b".to_owned());

        let plan = recipe.to_plan(&cmr)?;
        assert!(matches!(
            plan.steps.first(),
            Some(Step::SetCwd(cwd)) if cwd.encode() == "a/b"
        ));
        assert!(matches!(
            plan.steps.get(1),
            Some(Step::SetCwd(cwd)) if cwd.encode() == "../c"
        ));
        let Some(Step::Action { parameters, .. }) = plan.steps.get(2) else {
            panic!(
                "expected the raw action at step 2, got {:?}",
                plan.steps.get(2)
            );
        };
        let Some(ParameterValue::ParameterLink(name, link, _)) = parameters.0.first() else {
            panic!(
                "expected the raw linked action parameter, got {:?}",
                parameters.0.first()
            );
        };
        assert_eq!(name, "use_link");
        assert_eq!(link.encode(), "-R/./hello.txt");
        assert_eq!(
            plan.steps
                .iter()
                .filter(|step| matches!(step, Step::SetCwd(_)))
                .count(),
            2
        );
        assert_eq!(
            plan.init_steps
                .iter()
                .filter(|step| matches!(step, Step::Info(message) if message == "Recipe set CWD to 'a/b'"))
                .count(),
            1
        );
        assert!(!plan.steps.iter().any(
            |step| matches!(step, Step::Info(message) if message == "Recipe set CWD to 'a/b'")
        ));
        Ok(())
    }

    #[test]
    fn recipe_to_plan_rejects_invalid_programmatic_cwd() -> Result<(), Box<dyn std::error::Error>> {
        let mut recipe = super::Recipe::new(
            "".to_owned(),
            "Invalid CWD".to_owned(),
            "Invalid programmatic working key".to_owned(),
        )?;
        recipe.cwd = Some("/invalid".to_owned());

        let error = recipe
            .to_plan(&CommandMetadataRegistry::new())
            .expect_err("an absolute key is invalid in Recipe::cwd");
        assert_eq!(error.error_type, ErrorType::ParseError);
        Ok(())
    }

    #[test]
    fn recipe_plan_round_trip_keeps_raw_operands_and_prefix(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut cmr = CommandMetadataRegistry::new();
        cmr.add_command(
            CommandMetadata::new("action").with_argument(ArgumentInfo::any_argument("use_link")),
        );

        let mut recipe = super::Recipe::new(
            "-R-stored/./input.txt/-/action-~X~-R/./original.txt~E/result.txt".to_owned(),
            "Round trip".to_owned(),
            "Keep source-relative plan operands".to_owned(),
        )?
        .with_link("use_link".to_owned(), "-R/../linked.txt".to_owned());
        recipe.cwd = Some("a/b".to_owned());

        let recipe_json = serde_json::to_string(&recipe)?;
        let recipe_from_json: super::Recipe = serde_json::from_str(&recipe_json)?;
        assert_eq!(recipe_from_json, recipe);
        let recipe_yaml = serde_yaml::to_string(&recipe)?;
        let recipe_from_yaml: super::Recipe = serde_yaml::from_str(&recipe_yaml)?;
        assert_eq!(recipe_from_yaml, recipe);

        let mut plan = recipe.to_plan(&cmr)?;
        plan.query.source = QuerySource::String("recipe round trip".to_owned());
        let action = plan
            .steps
            .iter_mut()
            .find(|step| matches!(step, Step::Action { .. }))
            .expect("round-trip fixture should contain an action");
        let Step::Action {
            position,
            parameters,
            ..
        } = action
        else {
            unreachable!("the preceding search selected an action");
        };
        let expected_action_position = position.clone();
        let parameter = parameters
            .0
            .iter_mut()
            .find(|parameter| {
                matches!(parameter, ParameterValue::OverrideLink(name, _) if name == "use_link")
            })
            .expect("round-trip fixture should contain the link override");
        let ParameterValue::OverrideLink(_, linked_query) = parameter else {
            unreachable!("the preceding search selected an override link");
        };
        linked_query.source = QuerySource::Other("recipe override".to_owned());
        let expected_link_position = linked_query.position();

        let plan_json = serde_json::to_string(&plan)?;
        let plan_yaml = serde_yaml::to_string(&plan)?;
        for serialized in [&plan_json, &plan_yaml] {
            assert!(!serialized.contains("cwd_cursor"));
            assert!(!serialized.contains("defaulted_to_root"));
            assert!(!serialized.contains("context_cwd"));
        }
        let decoded_plans: Vec<Plan> = vec![
            serde_json::from_str(&plan_json)?,
            serde_yaml::from_str(&plan_yaml)?,
        ];
        for decoded in decoded_plans {
            assert_eq!(
                decoded.query.encode(),
                "-R-stored/./input.txt/-/action-~X~-R/./original.txt~E/result.txt"
            );
            assert_eq!(
                decoded.query.source,
                QuerySource::String("recipe round trip".to_owned())
            );
            assert!(matches!(
                decoded.steps.first(),
                Some(Step::SetCwd(cwd)) if cwd.encode() == "a/b"
            ));
            assert!(matches!(
                decoded.steps.get(1),
                Some(Step::GetResource(key)) if key.encode() == "./input.txt"
            ));
            assert_eq!(
                decoded
                    .init_steps
                    .iter()
                    .filter(|step| matches!(step, Step::Info(message) if message == "Recipe set CWD to 'a/b'"))
                    .count(),
                1
            );

            let decoded_action = decoded
                .steps
                .iter()
                .find(|step| matches!(step, Step::Action { .. }))
                .expect("decoded plan should contain an action");
            let Step::Action {
                position,
                parameters,
                ..
            } = decoded_action
            else {
                unreachable!("the preceding search selected an action");
            };
            assert_eq!(position, &expected_action_position);
            let decoded_parameter = parameters
                .0
                .iter()
                .find(|parameter| {
                    matches!(parameter, ParameterValue::OverrideLink(name, _) if name == "use_link")
                })
                .expect("decoded plan should contain the link override");
            let ParameterValue::OverrideLink(_, linked_query) = decoded_parameter else {
                unreachable!("the preceding search selected an override link");
            };
            assert_eq!(linked_query.encode(), "-R/../linked.txt");
            assert_eq!(
                linked_query.source,
                QuerySource::Other("recipe override".to_owned())
            );
            assert_eq!(linked_query.position(), expected_link_position);
        }
        Ok(())
    }

    #[test]
    fn serialization_keeps_raw_cwd_links_positions_and_no_runtime_schema(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut cmr = CommandMetadataRegistry::new();
        cmr.add_command(
            CommandMetadata::new("action").with_argument(ArgumentInfo::any_argument("use_link")),
        );
        let mut recipe = super::Recipe::new(
            "-R-cwd/../c/-/action-~X~-R/./hello.txt~E/result.txt".to_owned(),
            "Raw ordered CWD".to_owned(),
            "Preserve source-relative plan data during serialization".to_owned(),
        )?;
        recipe.cwd = Some("a/b".to_owned());

        let recipe_json = serde_json::to_value(&recipe)?;
        let recipe_yaml = serde_yaml::to_value(&recipe)?;
        let recipe_json_text = serde_json::to_string(&recipe_json)?;
        let recipe_yaml_text = serde_yaml::to_string(&recipe_yaml)?;
        for serialized in [&recipe_json_text, &recipe_yaml_text] {
            assert!(!serialized.contains("cwd_cursor"));
            assert!(!serialized.contains("defaulted_to_root"));
            assert!(!serialized.contains("context_cwd"));
        }
        let decoded_recipes: Vec<super::Recipe> = vec![
            serde_json::from_value(recipe_json)?,
            serde_yaml::from_value(recipe_yaml)?,
        ];
        assert!(decoded_recipes.iter().all(|decoded| decoded == &recipe));

        let mut plan = recipe.to_plan(&cmr)?;
        plan.query.source = QuerySource::String("raw serialization".to_owned());
        let action = plan
            .steps
            .iter_mut()
            .find(|step| matches!(step, Step::Action { .. }))
            .expect("serialized plan should contain an action");
        let Step::Action {
            position,
            parameters,
            ..
        } = action
        else {
            unreachable!("the preceding search selected an action");
        };
        let expected_action_position = position.clone();
        let ParameterValue::ParameterLink(_, linked_query, parameter_position) =
            &mut parameters.0[0]
        else {
            panic!("expected parsed parameter link");
        };
        linked_query.source = QuerySource::Other("raw linked query".to_owned());
        let expected_parameter_position = parameter_position.clone();
        let expected_link_position = linked_query.position();

        let plan_json = serde_json::to_value(&plan)?;
        let plan_yaml = serde_yaml::to_value(&plan)?;
        let plan_json_text = serde_json::to_string(&plan_json)?;
        let plan_yaml_text = serde_yaml::to_string(&plan_yaml)?;
        for serialized in [&plan_json_text, &plan_yaml_text] {
            assert!(!serialized.contains("cwd_cursor"));
            assert!(!serialized.contains("defaulted_to_root"));
            assert!(!serialized.contains("context_cwd"));
        }

        let decoded_plans: Vec<Plan> = vec![
            serde_json::from_value(plan_json)?,
            serde_yaml::from_value(plan_yaml)?,
        ];
        for decoded in decoded_plans {
            assert_eq!(
                decoded.query.encode(),
                "-R-cwd/../c/-/action-~X~-R/./hello.txt~E/result.txt"
            );
            assert_eq!(
                decoded.query.source,
                QuerySource::String("raw serialization".to_owned())
            );
            assert!(matches!(
                decoded.steps.first(),
                Some(Step::SetCwd(cwd)) if cwd.encode() == "a/b"
            ));
            assert!(matches!(
                decoded.steps.get(1),
                Some(Step::SetCwd(cwd)) if cwd.encode() == "../c"
            ));
            assert_eq!(
                decoded
                    .init_steps
                    .iter()
                    .filter(|step| matches!(step, Step::Info(message) if message == "Recipe set CWD to 'a/b'"))
                    .count(),
                1
            );

            let action = decoded
                .steps
                .iter()
                .find(|step| matches!(step, Step::Action { .. }))
                .expect("decoded plan should contain an action");
            let Step::Action {
                position,
                parameters,
                ..
            } = action
            else {
                unreachable!("the preceding search selected an action");
            };
            assert_eq!(position, &expected_action_position);
            let ParameterValue::ParameterLink(_, linked_query, parameter_position) =
                &parameters.0[0]
            else {
                panic!("expected decoded parameter link");
            };
            assert_eq!(parameter_position, &expected_parameter_position);
            assert_eq!(linked_query.encode(), "-R/./hello.txt");
            assert_eq!(
                linked_query.source,
                QuerySource::Other("raw linked query".to_owned())
            );
            assert_eq!(linked_query.position(), expected_link_position);
        }
        Ok(())
    }

    #[test]
    fn recipefile() {
        let recipe = super::Recipe::new("a".to_string(), "test title".to_string(), "".to_string())
            .unwrap()
            .with_argument("b".to_string(), serde_json::json!("c"));
        let mut recipelist = RecipeList::new();
        recipelist.add_recipe(recipe);
        eprintln!(
            "recipes.yaml:\n{}",
            serde_yaml::to_string(&recipelist).unwrap()
        );
    }
    #[tokio::test]
    async fn test_default_recipe_provider() {
        use crate::context::{EnvRef, Environment, SimpleEnvironment};
        use crate::metadata::Metadata;
        use crate::parse::parse_key;
        use crate::store::{AsyncMemoryStore, AsyncStore};
        use crate::value::Value;

        // Create an async memory store and populate it with recipes.yaml
        let memory_store = AsyncMemoryStore::new(&Key::new());

        // Create a recipe list
        let mut recipe_list = RecipeList::new();
        recipe_list.add_recipe(
            super::Recipe::new(
                "-R/hello/test.txt".to_string(),
                "Test Recipe".to_string(),
                "A test recipe".to_string(),
            )
            .unwrap(),
        );
        recipe_list.add_recipe(
            super::Recipe::new(
                "-R/data/another.json".to_string(),
                "Another Recipe".to_string(),
                "Another test recipe".to_string(),
            )
            .unwrap(),
        );

        // Serialize to YAML
        let yaml_content = serde_yaml::to_string(&recipe_list).unwrap();
        eprintln!("recipes.yaml content:\n{}", yaml_content);

        let mut authored_cwd_recipe = super::Recipe::new(
            "-R/data/authored.json".to_owned(),
            "Authored CWD".to_owned(),
            "CWD must be supplied by the provider".to_owned(),
        )
        .unwrap();
        authored_cwd_recipe.cwd = Some("yaml-authored".to_owned());
        let mut authored_cwd_list = RecipeList::new();
        authored_cwd_list.add_recipe(authored_cwd_recipe);
        let authored_cwd_yaml = serde_yaml::to_string(&authored_cwd_list).unwrap();

        // Store the recipes.yaml in memory at folder/recipes.yaml
        let recipes_key = parse_key("folder/recipes.yaml").unwrap();
        let metadata = Metadata::new();
        memory_store
            .set(&recipes_key, yaml_content.as_bytes(), &metadata)
            .await
            .unwrap();
        memory_store
            .set(
                &parse_key("hello/test.txt").unwrap(),
                "Hello, world!".as_bytes(),
                &metadata,
            )
            .await
            .unwrap();
        memory_store
            .set(
                &parse_key("invalid/recipes.yaml").unwrap(),
                authored_cwd_yaml.as_bytes(),
                &metadata,
            )
            .await
            .unwrap();

        // Create a SimpleEnvironment and set the async store
        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(memory_store));
        let envref: EnvRef<SimpleEnvironment<Value>> = env.to_ref();

        // Create a DefaultRecipeProvider
        let provider = super::DefaultRecipeProvider::new();

        // Test has_recipes
        let folder_key = parse_key("folder").unwrap();
        let has_recipes =
            super::AsyncRecipeProvider::has_recipes(&provider, &folder_key, envref.clone())
                .await
                .unwrap();
        assert!(has_recipes, "Should have recipes in folder");

        // Test get_recipes
        let recipes = provider
            .get_recipes(&folder_key, envref.clone())
            .await
            .unwrap();
        assert_eq!(recipes.len(), 2, "Should have 2 recipes");

        // Test assets_with_recipes
        let assets =
            super::AsyncRecipeProvider::assets_with_recipes(&provider, &folder_key, envref.clone())
                .await
                .unwrap();
        assert_eq!(assets.len(), 2, "Should have 2 assets with recipes");

        let asset_names: Vec<String> = assets.iter().map(|a| a.name.clone()).collect();
        assert!(asset_names.contains(&"test.txt".to_string()));
        assert!(asset_names.contains(&"another.json".to_string()));

        // Test recipe
        let test_recipe_key = parse_key("folder/test.txt").unwrap();
        let recipe =
            super::AsyncRecipeProvider::recipe(&provider, &test_recipe_key, envref.clone())
                .await
                .unwrap();
        assert_eq!(recipe.title, "Test Recipe");
        assert_eq!(recipe.description, "A test recipe");

        // Verify CWD was set correctly
        assert_eq!(recipe.cwd, Some("folder".to_string()));

        let authored_cwd_error = provider
            .get_recipes(&parse_key("invalid").unwrap(), envref.clone())
            .await
            .expect_err("recipes.yaml must not author cwd");
        assert_eq!(authored_cwd_error.error_type, ErrorType::NotSupported);

        // Test recipe_opt with existing recipe
        let recipe_opt =
            super::AsyncRecipeProvider::recipe_opt(&provider, &test_recipe_key, envref.clone())
                .await
                .unwrap();
        assert!(recipe_opt.is_some());

        // Test recipe_opt with non-existing recipe
        let nonexistent_key = parse_key("folder/nonexistent.txt").unwrap();
        let recipe_opt =
            super::AsyncRecipeProvider::recipe_opt(&provider, &nonexistent_key, envref.clone())
                .await
                .unwrap();
        assert!(recipe_opt.is_none());

        // Test contains
        let contains =
            super::AsyncRecipeProvider::contains(&provider, &test_recipe_key, envref.clone())
                .await
                .unwrap();
        assert!(contains, "Should contain test.txt recipe");

        let not_contains =
            super::AsyncRecipeProvider::contains(&provider, &nonexistent_key, envref.clone())
                .await
                .unwrap();
        assert!(!not_contains, "Should not contain nonexistent.txt recipe");
    }

    #[test]
    fn test_recipe_expires_default() {
        let recipe = super::Recipe::new(
            "test".to_string(),
            "Test".to_string(),
            "Test recipe".to_string(),
        )
        .unwrap();
        assert_eq!(recipe.expires, crate::expiration::Expires::Never);
    }

    #[test]
    fn test_recipe_expires_serialization() {
        let mut recipe = super::Recipe::new(
            "test".to_string(),
            "Test".to_string(),
            "Test recipe".to_string(),
        )
        .unwrap();
        recipe.expires = "in 5 min".parse().unwrap();
        let json = serde_json::to_string(&recipe).unwrap();
        let recipe2: super::Recipe = serde_json::from_str(&json).unwrap();
        assert_eq!(recipe2.expires, recipe.expires);
    }

    /// The document default is `default`: a configuration that says nothing about recipes gets
    /// working recipes.
    #[test]
    fn recipe_provider_choice_defaults_to_default() {
        assert_eq!(
            super::RecipeProviderChoice::default(),
            super::RecipeProviderChoice::Default
        );
    }

    #[test]
    fn recipe_provider_choice_round_trips_through_yaml() {
        for choice in [
            super::RecipeProviderChoice::Default,
            super::RecipeProviderChoice::Trivial,
        ] {
            let yaml = serde_yaml::to_string(&choice).unwrap();
            assert_eq!(yaml.trim(), choice.as_str());
            let back: super::RecipeProviderChoice = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(back, choice);
        }
    }

    #[test]
    fn recipe_provider_choice_round_trips_through_json() {
        for choice in [
            super::RecipeProviderChoice::Default,
            super::RecipeProviderChoice::Trivial,
        ] {
            let json = serde_json::to_string(&choice).unwrap();
            assert_eq!(json, format!("\"{}\"", choice.as_str()));
            let back: super::RecipeProviderChoice = serde_json::from_str(&json).unwrap();
            assert_eq!(back, choice);
        }
    }

    /// A configuration document may spell the empty provider `none` or `no_recipes`; both mean
    /// `trivial`, and serialization normalizes back to the canonical name.
    #[test]
    fn recipe_provider_choice_accepts_trivial_aliases() {
        for spelling in ["trivial", "none", "no_recipes"] {
            let from_yaml: super::RecipeProviderChoice =
                serde_yaml::from_str(spelling).unwrap_or_else(|e| panic!("{}: {}", spelling, e));
            assert_eq!(from_yaml, super::RecipeProviderChoice::Trivial);

            let from_json: super::RecipeProviderChoice =
                serde_json::from_str(&format!("\"{}\"", spelling)).unwrap();
            assert_eq!(from_json, super::RecipeProviderChoice::Trivial);

            let parsed: super::RecipeProviderChoice = spelling.parse().unwrap();
            assert_eq!(parsed, super::RecipeProviderChoice::Trivial);
        }
        assert_eq!(
            serde_yaml::to_string(&super::RecipeProviderChoice::Trivial)
                .unwrap()
                .trim(),
            "trivial"
        );
    }

    #[test]
    fn recipe_provider_choice_parses_and_displays_names() {
        assert_eq!(
            "default".parse::<super::RecipeProviderChoice>().unwrap(),
            super::RecipeProviderChoice::Default
        );
        assert_eq!(super::RecipeProviderChoice::Default.to_string(), "default");
        assert_eq!(super::RecipeProviderChoice::Trivial.to_string(), "trivial");

        let err = "postgres"
            .parse::<super::RecipeProviderChoice>()
            .unwrap_err();
        assert!(
            err.to_string().contains("postgres"),
            "error should name the rejected input: {}",
            err
        );

        // An unknown name is rejected by the deserializer too, rather than silently defaulting.
        assert!(serde_json::from_str::<super::RecipeProviderChoice>("\"postgres\"").is_err());
    }

    /// The two choices are distinguished by behaviour, not by type name: `default` resolves a
    /// recipe held in the environment's store, `trivial` resolves none.
    #[tokio::test]
    async fn recipe_provider_choice_yields_providers_that_differ_in_behaviour() {
        use crate::context::{EnvRef, Environment, SimpleEnvironment};
        use crate::metadata::Metadata;
        use crate::parse::parse_key;
        use crate::store::{AsyncMemoryStore, AsyncStore};
        use crate::value::Value;
        use std::sync::Arc;

        let memory_store = AsyncMemoryStore::new(&Key::new());
        let mut recipe_list = RecipeList::new();
        recipe_list.add_recipe(
            super::Recipe::new(
                "-R/hello/test.txt".to_string(),
                "Test Recipe".to_string(),
                "A test recipe".to_string(),
            )
            .unwrap(),
        );
        memory_store
            .set(
                &parse_key("folder/recipes.yaml").unwrap(),
                serde_yaml::to_string(&recipe_list).unwrap().as_bytes(),
                &Metadata::new(),
            )
            .await
            .unwrap();

        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(memory_store));
        let envref: EnvRef<SimpleEnvironment<Value>> = env.to_ref();

        let folder_key = parse_key("folder").unwrap();
        let recipe_key = parse_key("folder/test.txt").unwrap();

        type Env = SimpleEnvironment<Value>;

        let default: Arc<dyn super::AsyncRecipeProvider<Env>> =
            super::RecipeProviderChoice::Default.provider();
        assert!(
            default
                .has_recipes(&folder_key, envref.clone())
                .await
                .unwrap(),
            "the default choice must see the recipes.yaml in the store"
        );
        let recipe = default
            .recipe(&recipe_key, envref.clone())
            .await
            .expect("the default choice must resolve a recipe from the store");
        assert_eq!(recipe.title, "Test Recipe");

        let trivial: Box<dyn super::AsyncRecipeProvider<Env>> =
            super::RecipeProviderChoice::Trivial.boxed_provider();
        assert!(
            !trivial
                .has_recipes(&folder_key, envref.clone())
                .await
                .unwrap(),
            "the trivial choice must report no recipes even when the store holds them"
        );
        assert!(
            trivial
                .recipe_opt(&recipe_key, envref.clone())
                .await
                .unwrap()
                .is_none(),
            "the trivial choice must resolve no recipe"
        );
        assert!(
            trivial.recipe(&recipe_key, envref).await.is_err(),
            "a required lookup against the trivial choice is an error"
        );
    }
}

#[cfg(test)]
mod default_asset_flags_tests {
    use super::*;
    use crate::metadata::{AssetInfo, MetadataRecord};

    #[test]
    fn recipe_default_stored_and_cached_are_true() {
        let recipe = Recipe::default();
        assert!(recipe.stored());
        assert_eq!(recipe.cached, None);
        assert_eq!(recipe.effective_cache_strategy(CacheStrategy::All), CacheStrategy::All);
        assert_eq!(recipe.effective_cache_strategy(CacheStrategy::Result), CacheStrategy::Result);
    }

    #[test]
    fn recipe_explicit_stored_false_is_honored() {
        let mut recipe = Recipe::default();
        recipe.stored = Some(false);
        assert!(!recipe.stored());
        assert_eq!(recipe.cached, None); // unrelated field unaffected
    }

    #[test]
    fn recipe_explicit_cached_false_is_honored() {
        let mut recipe = Recipe::default();
        recipe.cached = Some(CacheStrategy::None);
        assert_eq!(recipe.effective_cache_strategy(CacheStrategy::All), CacheStrategy::None);
        assert_eq!(recipe.get_asset_info().expect("asset info").cached, Some(false));
    }

    #[test]
    fn metadata_record_default_stored_and_cached_are_true() {
        let record = MetadataRecord::default();
        assert!(record.stored());
        assert!(record.cached());
    }

    #[test]
    fn asset_info_default_stored_and_cached_are_true() {
        let info = AssetInfo::default();
        assert!(info.stored());
        assert!(info.cached());
    }

    #[test]
    fn asset_info_stored_and_cached_propagate_independently() {
        let mut info = AssetInfo::default();
        info.stored = Some(false);
        info.cached = Some(true);
        assert!(!info.stored());
        assert!(info.cached());
    }

    #[test]
    fn recipe_yaml_without_stored_deserializes_as_true() {
        let yaml = "query: select 1\n";
        let recipe: Recipe = serde_yaml::from_str(yaml).expect("deserialize");
        assert!(recipe.stored());
    }

    #[test]
    fn recipe_json_without_cached_deserializes_as_true() {
        let json = r#"{"query": "select 1"}"#;
        let recipe: Recipe = serde_json::from_str(json).expect("deserialize");
        assert_eq!(recipe.cached, None);
    }

    /// plan-policy: a recipe written with the boolean form still loads (`false` is `none`), the
    /// words load, `default` is the same as absent, and the field is written as the word.
    #[test]
    fn recipe_cached_accepts_booleans_words_and_default() {
        let old: Recipe = serde_yaml::from_str("query: a\ncached: false\n").expect("bool");
        assert_eq!(old.cached, Some(CacheStrategy::None));
        let result: Recipe = serde_yaml::from_str("query: a\ncached: result\n").expect("word");
        assert_eq!(result.cached, Some(CacheStrategy::Result));
        let default: Recipe = serde_yaml::from_str("query: a\ncached: default\n").expect("default");
        assert_eq!(default.cached, None);
        let written = serde_yaml::to_string(&result).expect("serialize");
        assert!(written.contains("cached: result"), "{written}");
        let invalid: Result<Recipe, _> = serde_yaml::from_str("query: a\ncached: some\n");
        assert!(invalid.is_err());
    }

    #[test]
    fn recipe_yaml_with_stored_false_deserializes_as_false() {
        let yaml = "query: select 1\nstored: false\n";
        let recipe: Recipe = serde_yaml::from_str(yaml).expect("deserialize");
        assert!(!recipe.stored());
    }

    #[test]
    fn recipe_serializes_true_values_as_absent() {
        // `skip_serializing_if = "Option::is_none"`: the common case (both true) round-trips to
        // the same compact YAML/JSON a recipe author would write by hand.
        let recipe = Recipe::default();
        let json = serde_json::to_string(&recipe).expect("serialize");
        assert!(!json.contains("\"stored\""));
        assert!(!json.contains("\"cached\""));
    }
}

#[cfg(test)]
mod recipe_provider_chain_tests {
    use super::*;
    use std::{collections::HashMap, sync::Arc};

    use crate::{context::SimpleEnvironment, parse::parse_key, value::Value};

    type TestEnv = SimpleEnvironment<Value>;

    struct MockProvider {
        recipes: HashMap<Key, Recipe>,
        dirs: HashMap<Key, Vec<ResourceName>>,
    }
    impl MockProvider {
        fn new(entries: Vec<(&str, Option<Recipe>)>) -> Self {
            let recipes = entries
                .into_iter()
                .filter_map(|(k, r)| r.map(|r| (parse_key(k).expect("test key"), r)))
                .collect();
            MockProvider {
                recipes,
                dirs: HashMap::new(),
            }
        }
        fn with_assets(entries: Vec<(&str, Vec<&str>)>) -> Self {
            let dirs = entries
                .into_iter()
                .map(|(k, names)| {
                    (
                        parse_key(k).expect("test key"),
                        // `ResourceName` has no `FromStr`; `new` is its constructor (query.rs:726).
                        names
                            .into_iter()
                            .map(|n| ResourceName::new(n.to_string()))
                            .collect(),
                    )
                })
                .collect();
            MockProvider {
                recipes: HashMap::new(),
                dirs,
            }
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncRecipeProvider<TestEnv> for MockProvider {
        async fn has_recipes(&self, key: &Key, _envref: EnvRef<TestEnv>) -> Result<bool, Error> {
            Ok(self.dirs.contains_key(key))
        }
        async fn assets_with_recipes(
            &self,
            key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Vec<ResourceName>, Error> {
            Ok(self.dirs.get(key).cloned().unwrap_or_default())
        }
        async fn recipe_plan(&self, key: &Key, _envref: EnvRef<TestEnv>) -> Result<Plan, Error> {
            Err(Error::key_not_found(key))
        }
        async fn recipe(&self, key: &Key, envref: EnvRef<TestEnv>) -> Result<Recipe, Error> {
            self.recipe_opt(key, envref)
                .await?
                .ok_or_else(|| Error::key_not_found(key))
        }
        async fn recipe_opt(
            &self,
            key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Option<Recipe>, Error> {
            Ok(self.recipes.get(key).cloned())
        }
    }

    fn envref() -> EnvRef<TestEnv> {
        TestEnv::new().to_ref()
    }

    /// AC-7: a key only one member has a recipe for resolves whatever the order.
    #[tokio::test]
    async fn single_some_is_used() -> Result<(), Error> {
        let key = parse_key("a")?;
        for owner_first in [true, false] {
            let owner: Arc<dyn AsyncRecipeProvider<TestEnv>> =
                Arc::new(MockProvider::new(vec![("a", Some(Recipe::default()))]));
            let other: Arc<dyn AsyncRecipeProvider<TestEnv>> =
                Arc::new(MockProvider::new(vec![("a", None)]));
            let members = if owner_first {
                vec![owner, other]
            } else {
                vec![other, owner]
            };
            let chain = RecipeProviderChain::new(members);
            assert!(chain.recipe_opt(&key, envref()).await?.is_some());
            assert!(chain.can_make(&key, envref()).await?);
        }
        Ok(())
    }

    /// AC-11: two members with a recipe for one key fail with a configuration error naming both,
    /// in either order.
    #[tokio::test]
    async fn a_key_two_members_define_is_refused_in_any_order() -> Result<(), Error> {
        let key = parse_key("a")?;
        for (first, second) in [("first", "second"), ("second", "first")] {
            let chain = RecipeProviderChain::named(vec![
                (
                    first.to_string(),
                    Arc::new(MockProvider::new(vec![("a", Some(Recipe::default()))]))
                        as Arc<dyn AsyncRecipeProvider<TestEnv>>,
                ),
                (
                    second.to_string(),
                    Arc::new(MockProvider::new(vec![("a", Some(Recipe::default()))])),
                ),
            ]);
            let error = chain
                .recipe_opt(&key, envref())
                .await
                .expect_err("two owners must be refused");
            assert_eq!(error.error_type, ErrorType::ConfigurationError);
            assert!(error.message.contains(first) && error.message.contains(second));
            let first_at = error
                .message
                .find(&format!("'{}'", first))
                .expect("first named");
            let second_at = error
                .message
                .find(&format!("'{}'", second))
                .expect("second named");
            assert!(first_at < second_at, "members are named in list order");
            assert!(chain.recipe(&key, envref()).await.is_err());
            assert!(chain.can_make(&key, envref()).await.is_err());
        }
        Ok(())
    }

    /// AC-11: a failing member fails the lookup even when another member owns the key, in either
    /// order.
    #[tokio::test]
    async fn a_failing_member_fails_the_lookup_in_any_order() -> Result<(), Error> {
        struct Failing;
        #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
        #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
        impl AsyncRecipeProvider<TestEnv> for Failing {
            async fn has_recipes(&self, _key: &Key, _e: EnvRef<TestEnv>) -> Result<bool, Error> {
                Ok(false)
            }
            async fn assets_with_recipes(
                &self,
                _key: &Key,
                _envref: EnvRef<TestEnv>,
            ) -> Result<Vec<ResourceName>, Error> {
                Ok(Vec::new())
            }
            async fn recipe_plan(&self, key: &Key, _e: EnvRef<TestEnv>) -> Result<Plan, Error> {
                Err(Error::key_not_found(key))
            }
            async fn recipe(&self, key: &Key, _e: EnvRef<TestEnv>) -> Result<Recipe, Error> {
                Err(Error::key_not_found(key))
            }
            async fn recipe_opt(
                &self,
                _key: &Key,
                _e: EnvRef<TestEnv>,
            ) -> Result<Option<Recipe>, Error> {
                Err(Error::general_error("malformed".to_string()))
            }
        }
        let key = parse_key("a")?;
        for failing_first in [true, false] {
            let owner: Arc<dyn AsyncRecipeProvider<TestEnv>> =
                Arc::new(MockProvider::new(vec![("a", Some(Recipe::default()))]));
            let failing: Arc<dyn AsyncRecipeProvider<TestEnv>> = Arc::new(Failing);
            let members = if failing_first {
                vec![failing, owner]
            } else {
                vec![owner, failing]
            };
            let chain = RecipeProviderChain::new(members);
            let error = chain.recipe_opt(&key, envref()).await.expect_err("fails");
            assert_eq!(error.message, "malformed");
        }
        Ok(())
    }

    /// AC-1: members carry their names in list order; `new` and `push` name them by position.
    #[tokio::test]
    async fn named_chain_reports_member_names() -> Result<(), Error> {
        let chain: RecipeProviderChain<TestEnv> = RecipeProviderChain::named(vec![
            ("recipes_yaml".to_string(), Arc::new(TrivialRecipeProvider)),
            ("manifest".to_string(), Arc::new(TrivialRecipeProvider)),
        ]);
        assert_eq!(chain.names(), vec!["recipes_yaml", "manifest"]);
        Ok(())
    }

    #[tokio::test]
    async fn push_names_members_by_position() -> Result<(), Error> {
        let mut chain: RecipeProviderChain<TestEnv> =
            RecipeProviderChain::new(vec![Arc::new(TrivialRecipeProvider)]);
        chain.push(Arc::new(TrivialRecipeProvider));
        assert_eq!(chain.names(), vec!["#0", "#1"]);
        assert_eq!(chain.len(), 2);
        assert!(!chain.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn can_make_is_true_if_any_provider_has_the_recipe() -> Result<(), Error> {
        let provider1 = MockProvider::new(vec![("dir/a", Some(Recipe::default()))]);
        let provider2 = MockProvider::new(vec![("dir/b", Some(Recipe::default()))]);
        let chain = RecipeProviderChain::new(vec![Arc::new(provider1), Arc::new(provider2)]);
        assert!(chain.can_make(&parse_key("dir/a")?, envref()).await?);
        assert!(chain.can_make(&parse_key("dir/b")?, envref()).await?);
        assert!(!chain.can_make(&parse_key("dir/c")?, envref()).await?);
        // The mocks declare recipes but list nothing, so nothing is "shown".
        assert!(!chain.contains(&parse_key("dir/a")?, envref()).await?);
        Ok(())
    }

    /// Produces `<name>.gen` in any folder; lists nothing.
    struct PatternProvider;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncRecipeProvider<TestEnv> for PatternProvider {
        async fn has_recipes(&self, _key: &Key, _envref: EnvRef<TestEnv>) -> Result<bool, Error> {
            Ok(false)
        }
        async fn assets_with_recipes(
            &self,
            _key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Vec<ResourceName>, Error> {
            Ok(vec![])
        }
        async fn recipe_plan(&self, key: &Key, _envref: EnvRef<TestEnv>) -> Result<Plan, Error> {
            Err(Error::key_not_found(key))
        }
        async fn recipe(&self, key: &Key, envref: EnvRef<TestEnv>) -> Result<Recipe, Error> {
            self.recipe_opt(key, envref)
                .await?
                .ok_or_else(|| Error::key_not_found(key))
        }
        async fn recipe_opt(
            &self,
            key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Option<Recipe>, Error> {
            Ok(key
                .filename()
                .filter(|n| n.name.ends_with(".gen"))
                .map(|_| Recipe::default()))
        }
    }

    /// Records every `directory_changed` argument.
    struct RecordingProvider {
        seen: std::sync::Mutex<Vec<Key>>,
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncRecipeProvider<TestEnv> for RecordingProvider {
        async fn has_recipes(&self, _key: &Key, _envref: EnvRef<TestEnv>) -> Result<bool, Error> {
            Ok(false)
        }
        async fn assets_with_recipes(
            &self,
            _key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Vec<ResourceName>, Error> {
            Ok(vec![])
        }
        async fn recipe_plan(&self, key: &Key, _envref: EnvRef<TestEnv>) -> Result<Plan, Error> {
            Err(Error::key_not_found(key))
        }
        async fn recipe(&self, key: &Key, _envref: EnvRef<TestEnv>) -> Result<Recipe, Error> {
            Err(Error::key_not_found(key))
        }
        async fn recipe_opt(
            &self,
            _key: &Key,
            _envref: EnvRef<TestEnv>,
        ) -> Result<Option<Recipe>, Error> {
            Ok(None)
        }
        async fn directory_changed(&self, dir: &Key) {
            if let Ok(mut seen) = self.seen.lock() {
                seen.push(dir.clone());
            }
        }
    }

    #[tokio::test]
    async fn on_demand_provider_splits_contains_and_can_make() -> Result<(), Error> {
        let provider = PatternProvider;
        let key = parse_key("a/x.gen")?;
        assert!(!provider.contains(&key, envref()).await?);
        assert!(provider.can_make(&key, envref()).await?);
        assert!(!provider.can_make(&parse_key("a/x.txt")?, envref()).await?);
        Ok(())
    }

    #[tokio::test]
    async fn chain_forwards_contains_and_can_make() -> Result<(), Error> {
        let listing = MockProvider::with_assets(vec![("dir", vec!["a"])]);
        let chain = RecipeProviderChain::new(vec![Arc::new(PatternProvider), Arc::new(listing)]);
        let listed = parse_key("dir/a")?;
        let produced = parse_key("dir/x.gen")?;
        assert!(chain.contains(&listed, envref()).await?);
        assert!(!chain.contains(&produced, envref()).await?);
        assert!(chain.can_make(&produced, envref()).await?);
        Ok(())
    }

    #[tokio::test]
    async fn can_make_propagates_recipe_errors() {
        struct Failing;
        #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
        #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
        impl AsyncRecipeProvider<TestEnv> for Failing {
            async fn has_recipes(&self, _k: &Key, _e: EnvRef<TestEnv>) -> Result<bool, Error> {
                Ok(false)
            }
            async fn assets_with_recipes(
                &self,
                _k: &Key,
                _e: EnvRef<TestEnv>,
            ) -> Result<Vec<ResourceName>, Error> {
                Ok(vec![])
            }
            async fn recipe_plan(&self, k: &Key, _e: EnvRef<TestEnv>) -> Result<Plan, Error> {
                Err(Error::key_not_found(k))
            }
            async fn recipe(&self, k: &Key, _e: EnvRef<TestEnv>) -> Result<Recipe, Error> {
                Err(Error::key_not_found(k))
            }
            async fn recipe_opt(
                &self,
                _k: &Key,
                _e: EnvRef<TestEnv>,
            ) -> Result<Option<Recipe>, Error> {
                Err(Error::general_error("malformed recipes".to_string()))
            }
        }
        let key = parse_key("a/b").expect("test key");
        assert!(Failing.can_make(&key, envref()).await.is_err());
    }

    #[tokio::test]
    async fn chain_forwards_directory_changed() -> Result<(), Error> {
        let first = Arc::new(RecordingProvider {
            seen: Default::default(),
        });
        let second = Arc::new(RecordingProvider {
            seen: Default::default(),
        });
        let chain = RecipeProviderChain::new(vec![first.clone(), second.clone()]);
        chain.directory_changed(&parse_key("a/b")?).await;
        assert_eq!(*first.seen.lock().unwrap(), vec![parse_key("a/b")?]);
        assert_eq!(*second.seen.lock().unwrap(), vec![parse_key("a/b")?]);
        Ok(())
    }

    #[tokio::test]
    async fn default_directory_changed_is_a_no_op() -> Result<(), Error> {
        MockProvider::new(vec![])
            .directory_changed(&parse_key("a")?)
            .await;
        Ok(())
    }

    #[tokio::test]
    async fn assets_with_recipes_is_the_union_without_duplicates() -> Result<(), Error> {
        let provider1 = MockProvider::with_assets(vec![("folder", vec!["a", "b"])]);
        let provider2 = MockProvider::with_assets(vec![("folder", vec!["b", "c"])]);
        let chain = RecipeProviderChain::new(vec![Arc::new(provider1), Arc::new(provider2)]);
        let assets = chain
            .assets_with_recipes(&parse_key("folder")?, envref())
            .await?;
        assert_eq!(assets.len(), 3);
        Ok(())
    }

    #[tokio::test]
    async fn push_adds_a_provider_after_construction() -> Result<(), Error> {
        let mut chain: RecipeProviderChain<TestEnv> = RecipeProviderChain::new(vec![]);
        chain.push(Arc::new(MockProvider::new(vec![(
            "a",
            Some(Recipe::default()),
        )])));
        assert!(chain
            .recipe_opt(&parse_key("a")?, envref())
            .await?
            .is_some());
        Ok(())
    }

    #[tokio::test]
    async fn recipe_opt_is_none_when_no_provider_has_the_key() -> Result<(), Error> {
        let chain: RecipeProviderChain<TestEnv> =
            RecipeProviderChain::new(vec![Arc::new(MockProvider::new(vec![]))]);
        assert!(chain
            .recipe_opt(&parse_key("missing")?, envref())
            .await?
            .is_none());
        Ok(())
    }

    /// `EnvironmentBuilder::with_appended_recipe_provider` composes `RecipeProviderChain::new([base,
    /// appended…])`, base first — so a key served by both the configured provider and an appended
    /// one resolves to the configured provider's recipe (Phase 4 decision 1).
    #[tokio::test]
    async fn appended_provider_is_consulted_after_the_configured_one() -> Result<(), Error> {
        use crate::environment_builder::EnvironmentBuilder;

        let mut configured_recipe = Recipe::default();
        configured_recipe.title = "configured".to_string();
        let mut appended_recipe = Recipe::default();
        appended_recipe.title = "appended".to_string();

        let configured_provider = MockProvider::new(vec![
            ("a", Some(configured_recipe)),
            ("only/configured", Some(Recipe::default())),
        ]);
        let appended_provider = MockProvider::new(vec![
            ("a", Some(appended_recipe)),
            ("only/appended", Some(Recipe::default())),
        ]);

        let envref = EnvironmentBuilder::<Value>::new()
            .with_recipe_provider(Arc::new(configured_provider))
            .with_appended_recipe_provider(Arc::new(appended_provider))
            .build()?;

        let provider = envref.get_recipe_provider();
        // Both members are consulted: each serves its own keys…
        for key in ["only/configured", "only/appended"] {
            assert!(provider
                .recipe_opt(&parse_key(key)?, envref.clone())
                .await?
                .is_some());
        }
        // …and a key both define is refused rather than silently given to the first (AC-11).
        let error = provider
            .recipe_opt(&parse_key("a")?, envref.clone())
            .await
            .expect_err("a key two members define is a configuration error");
        assert_eq!(error.error_type, ErrorType::ConfigurationError);
        Ok(())
    }
}

/// A key the store refuses as unsupported holds no `recipes.yaml`: the default provider answers
/// "no recipe" rather than failing the query that asked.
#[cfg(test)]
mod set_cwd_tests {
    //! `recipe-list-set-cwd-validation`: `RecipeList::set_cwd` validates the whole list first.
    use super::*;

    fn list(entries: &[(&str, Option<&str>)]) -> Result<RecipeList, Error> {
        let mut list = RecipeList::new();
        for (query, cwd) in entries {
            let mut recipe = Recipe::new(query.to_string(), String::new(), String::new())?;
            recipe.cwd = cwd.map(str::to_owned);
            list.add_recipe(recipe);
        }
        Ok(list)
    }

    #[test]
    fn set_cwd_failure_leaves_the_list_unchanged() -> Result<(), Error> {
        let mut recipes = list(&[
            ("a/x.txt", None),
            ("b/y.txt", None),
            ("c/z.txt", Some("other")),
        ])?;
        let before = recipes.recipes.clone();
        assert!(recipes.set_cwd("data".to_owned()).is_err());
        assert_eq!(recipes.recipes, before);
        Ok(())
    }

    #[test]
    fn set_cwd_error_names_every_offending_recipe() -> Result<(), Error> {
        let mut recipes = list(&[
            ("a/x.txt", None),
            ("b/y.txt", Some("one")),
            ("c/z.txt", None),
            ("d/w.txt", Some("two")),
        ])?;
        let err = recipes
            .set_cwd("data".to_owned())
            .expect_err("two offenders");
        assert_eq!(err.error_type, ErrorType::NotSupported);
        assert!(
            err.message
                .starts_with("CWD can't be explicitly specified in a recipe"),
            "{}",
            err.message
        );
        for part in [
            "recipes[1]",
            "b/y.txt",
            "'one'",
            "recipes[3]",
            "d/w.txt",
            "'two'",
        ] {
            assert!(err.message.contains(part), "{part}: {}", err.message);
        }
        assert!(!err.message.contains("recipes[0]"), "{}", err.message);
        Ok(())
    }

    #[test]
    fn set_cwd_sets_every_recipe() -> Result<(), Error> {
        let mut recipes = list(&[("a/x.txt", None), ("b/y.txt", None)])?;
        recipes.set_cwd("data".to_owned())?;
        assert!(recipes
            .recipes
            .iter()
            .all(|recipe| recipe.cwd.as_deref() == Some("data")));
        Ok(())
    }
}

#[cfg(test)]
mod unsupported_key_tests {
    use super::*;
    use crate::context::SimpleEnvironment;
    use crate::metadata::Metadata;
    use crate::store::AsyncStore;
    use crate::value::Value;

    /// Refuses every key, as a store router does for a key no member covers.
    struct RefusingStore;

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncStore for RefusingStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            Err(Error::key_not_supported(key, "refusing"))
        }
        async fn set_metadata(&self, key: &Key, _metadata: &Metadata) -> Result<(), Error> {
            Err(Error::key_not_supported(key, "refusing"))
        }
        async fn contains(&self, key: &Key) -> Result<bool, Error> {
            Err(Error::key_not_supported(key, "refusing"))
        }
    }

    #[tokio::test]
    async fn default_provider_finds_no_recipe_under_an_unsupported_key() -> Result<(), Error> {
        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(RefusingStore));
        let envref = env.to_ref();
        let key = parse_key("data/input.txt")?;

        assert!(
            !DefaultRecipeProvider::new()
                .has_recipes(&key.parent(), envref.clone())
                .await?
        );
        assert!(DefaultRecipeProvider::new()
            .recipe_opt(&key, envref.clone())
            .await?
            .is_none());
        assert!(
            !DefaultRecipeProvider::new()
                .contains(&key, envref.clone())
                .await?
        );
        // `recipe` reads the file directly; an unsupported key is still "no recipe".
        let err = DefaultRecipeProvider::new()
            .recipe(&key, envref)
            .await
            .expect_err("no recipe");
        assert!(err.message.contains("No recipe found"), "{}", err.message);
        Ok(())
    }
}

#[cfg(test)]
mod read_error_tests {
    //! `recipes-yaml-read-errors-propagate`: only a missing file or an unsupported key reads as
    //! "no recipes".
    use super::*;
    use crate::context::SimpleEnvironment;
    use crate::metadata::Metadata;
    use crate::store::{AsyncMemoryStore, AsyncStore};
    use crate::value::Value;
    use std::sync::Mutex;

    /// Holds `recipes.yaml` but cannot read it, until `serve` gives it bytes.
    struct UnreadableStore {
        served: Mutex<Option<Vec<u8>>>,
    }

    impl UnreadableStore {
        fn new() -> Self {
            UnreadableStore {
                served: Mutex::new(None),
            }
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncStore for UnreadableStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            let served = self
                .served
                .lock()
                .map_err(|e| Error::general_error(e.to_string()))?
                .clone();
            match served {
                Some(bytes) => Ok((bytes, Metadata::new())),
                None => Err(Error::key_read_error(
                    key,
                    "unreadable",
                    "permission denied",
                )),
            }
        }
        async fn set_metadata(&self, key: &Key, _metadata: &Metadata) -> Result<(), Error> {
            Err(Error::key_not_supported(key, "unreadable"))
        }
        async fn contains(&self, _key: &Key) -> Result<bool, Error> {
            Ok(true)
        }
    }

    fn assert_read_error(result: Result<impl std::fmt::Debug, Error>, what: &str) {
        let err = result.expect_err(what);
        assert_eq!(err.error_type, ErrorType::KeyReadError, "{what}: {err}");
        assert_eq!(err.key.as_deref(), Some("data/recipes.yaml"), "{what}");
    }

    #[tokio::test]
    async fn unreadable_recipes_yaml_is_an_error() -> Result<(), Error> {
        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(UnreadableStore::new()));
        let envref = env.to_ref();
        let provider = DefaultRecipeProvider::new();
        let key = parse_key("data/top.csv")?;
        let dir = key.parent();

        assert_read_error(
            provider.recipe_opt(&key, envref.clone()).await,
            "recipe_opt",
        );
        assert_read_error(provider.recipe(&key, envref.clone()).await, "recipe");
        assert_read_error(
            provider.assets_with_recipes(&dir, envref.clone()).await,
            "assets_with_recipes",
        );
        assert_read_error(provider.get_recipes(&dir, envref).await, "get_recipes");
        Ok(())
    }

    #[tokio::test]
    async fn read_failure_is_not_cached() -> Result<(), Box<dyn std::error::Error>> {
        let store = Arc::new(UnreadableStore::new());
        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(SharedStore(store.clone())));
        let envref = env.to_ref();
        let provider = DefaultRecipeProvider::new();
        let key = parse_key("data/top.csv")?;

        assert!(provider.recipe_opt(&key, envref.clone()).await.is_err());
        let mut list = RecipeList::new();
        list.add_recipe(Recipe::new(
            "make/top.csv".to_owned(),
            "Top".to_owned(),
            String::new(),
        )?);
        *store
            .served
            .lock()
            .map_err(|e| Error::general_error(e.to_string()))? =
            Some(serde_yaml::to_string(&list)?.into_bytes());
        let recipe = provider.recipe_opt(&key, envref).await?;
        assert_eq!(recipe.map(|r| r.title), Some("Top".to_owned()));
        Ok(())
    }

    #[tokio::test]
    async fn missing_recipes_yaml_is_no_recipes() -> Result<(), Error> {
        let mut env = SimpleEnvironment::<Value>::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        let envref = env.to_ref();
        let provider = DefaultRecipeProvider::new();
        let key = parse_key("data/top.csv")?;

        assert!(provider.recipe_opt(&key, envref.clone()).await?.is_none());
        let err = provider.recipe(&key, envref).await.expect_err("no recipe");
        assert!(err.message.contains("No recipe found"), "{}", err.message);
        Ok(())
    }

    /// Lets the test keep a handle on the store it gives the environment.
    struct SharedStore(Arc<UnreadableStore>);

    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    impl AsyncStore for SharedStore {
        async fn get(&self, key: &Key) -> Result<(Vec<u8>, Metadata), Error> {
            self.0.get(key).await
        }
        async fn set_metadata(&self, key: &Key, metadata: &Metadata) -> Result<(), Error> {
            self.0.set_metadata(key, metadata).await
        }
        async fn contains(&self, key: &Key) -> Result<bool, Error> {
            self.0.contains(key).await
        }
    }
}

#[cfg(test)]
mod recipe_cache_tests {
    //! The per-directory recipe cache of [`DefaultRecipeProvider`]
    //! (`specs/design/dependency-chain-analysis-cost/`, Phase 3 U12-U14).
    use super::*;
    use crate::context::SimpleEnvironment;
    use crate::metadata::Metadata;
    use crate::parse::parse_key;
    use crate::store::AsyncMemoryStore;
    use crate::value::Value;
    use std::sync::atomic::Ordering;

    type TestEnv = SimpleEnvironment<Value>;

    fn env() -> EnvRef<TestEnv> {
        let mut env = TestEnv::new();
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.to_ref()
    }

    async fn write_recipes(envref: &EnvRef<TestEnv>, yaml: &str) -> Result<(), Error> {
        envref
            .get_async_store()
            .set(&parse_key("data/recipes.yaml")?, yaml.as_bytes(), &Metadata::new())
            .await
    }

    fn yaml(recipes: &[(&str, &str)]) -> Result<String, Error> {
        let mut list = RecipeList::new();
        for (query, title) in recipes {
            list.add_recipe(Recipe::new(query.to_string(), title.to_string(), String::new())?);
        }
        serde_yaml::to_string(&list).map_err(|e| Error::general_error(e.to_string()))
    }

    /// `recipe-list-set-cwd-validation` AC-1, through the provider.
    #[tokio::test]
    async fn explicit_cwd_in_recipes_yaml_names_the_recipe(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(
            &envref,
            "recipes:\n  - query: -R/data/sales.csv/-/to_text/sales.txt\n  - query: -R/data/sales.csv/-/to_text/explicit.txt\n    cwd: other\n",
        )
        .await?;
        let err = DefaultRecipeProvider::new()
            .recipe_opt(&parse_key("data/sales.txt")?, envref)
            .await
            .expect_err("an explicit cwd is refused");
        assert_eq!(err.error_type, ErrorType::NotSupported);
        // `Error::with_key` records the key in the `query` field today (`error-with-key-field`).
        assert_eq!(err.key.as_deref().or(err.query.as_deref()), Some("data"));
        for part in ["recipes[1]", "explicit.txt", "'other'"] {
            assert!(err.message.contains(part), "{part}: {}", err.message);
        }
        Ok(())
    }

    #[tokio::test]
    async fn recipe_cache_hits_without_reparse() -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(&envref, &yaml(&[("make/a.txt", "A"), ("make/b.txt", "B")])?).await?;
        let provider = DefaultRecipeProvider::new();
        let a = provider.recipe_opt(&parse_key("data/a.txt")?, envref.clone()).await?;
        let b = provider.recipe_opt(&parse_key("data/b.txt")?, envref.clone()).await?;
        assert_eq!(a.map(|r| r.title), Some("A".to_owned()));
        assert_eq!(b.map(|r| r.title), Some("B".to_owned()));
        assert_eq!(provider.parses.load(Ordering::SeqCst), 1);
        // The cached recipes carry the directory as their working key, as a fresh parse does.
        let recipe = provider.recipe(&parse_key("data/a.txt")?, envref).await?;
        assert_eq!(recipe.cwd.as_deref(), Some("data"));
        Ok(())
    }

    #[tokio::test]
    async fn recipe_cache_sees_out_of_band_edit() -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(&envref, &yaml(&[("make/a.txt", "Before")])?).await?;
        let provider = DefaultRecipeProvider::new();
        let key = parse_key("data/a.txt")?;
        assert_eq!(provider.recipe(&key, envref.clone()).await?.title, "Before");
        // Written straight to the store: no manager, no `directory_changed`.
        write_recipes(&envref, &yaml(&[("make/a.txt", "After")])?).await?;
        assert_eq!(provider.recipe(&key, envref).await?.title, "After");
        assert_eq!(provider.parses.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[tokio::test]
    async fn recipe_cache_first_duplicate_wins() -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(&envref, &yaml(&[("make/a.txt", "First"), ("other/a.txt", "Second")])?)
            .await?;
        let provider = DefaultRecipeProvider::new();
        let recipe = provider.recipe_opt(&parse_key("data/a.txt")?, envref.clone()).await?;
        assert_eq!(recipe.map(|r| r.title), Some("First".to_owned()));
        let list = provider.get_recipes(&parse_key("data")?, envref).await?;
        assert_eq!(list.get("a.txt").map(|r| r.title.clone()), Some("First".to_owned()));
        Ok(())
    }

    #[tokio::test]
    async fn recipe_cache_does_not_cache_malformed_yaml() -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(&envref, "recipes: [ this is: not valid").await?;
        let provider = DefaultRecipeProvider::new();
        let key = parse_key("data/a.txt")?;
        assert!(provider.recipe_opt(&key, envref.clone()).await.is_err());
        assert!(provider.recipe_opt(&key, envref.clone()).await.is_err());
        assert_eq!(provider.parses.load(Ordering::SeqCst), 2, "each lookup tries again");
        write_recipes(&envref, &yaml(&[("make/a.txt", "Fixed")])?).await?;
        assert_eq!(
            provider.recipe_opt(&key, envref).await?.map(|r| r.title),
            Some("Fixed".to_owned())
        );
        Ok(())
    }

    /// `liquers-py-recipes` Phase 4 step 2: the public plan builder is the built-in provider's.
    #[tokio::test]
    async fn plan_with_dependencies_matches_the_default_provider(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut environment = TestEnv::new();
        environment.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        environment
            .get_mut_command_metadata_registry()
            .add_command(&crate::command_metadata::CommandMetadata::new("make"));
        let envref = environment.to_ref();
        write_recipes(&envref, &yaml(&[("-R/data/in.txt/-/make/a.txt", "A")])?).await?;
        let key = parse_key("data/a.txt")?;
        let provider = DefaultRecipeProvider::new();
        let built_in = provider.recipe_plan(&key, envref.clone()).await?;
        let recipe = provider.recipe(&key, envref.clone()).await?;
        let public = recipe.plan_with_dependencies(envref, Some(&key)).await?;
        assert_eq!(serde_json::to_value(&public)?, serde_json::to_value(&built_in)?);
        Ok(())
    }

    #[tokio::test]
    async fn default_recipe_provider_new_equals_default() -> Result<(), Box<dyn std::error::Error>> {
        let envref = env();
        write_recipes(&envref, &yaml(&[("make/a.txt", "A")])?).await?;
        let key = parse_key("data/a.txt")?;
        let from_new = DefaultRecipeProvider::new().recipe(&key, envref.clone()).await?;
        let from_default = DefaultRecipeProvider::default().recipe(&key, envref).await?;
        assert_eq!(from_new.title, from_default.title);
        Ok(())
    }
}

#[cfg(test)]
mod recipes_config_tests {
    //! `recipe-provider-chain-config` Phase 3: the `recipes:` forms, factories and resolution.
    use super::*;
    use crate::{context::SimpleEnvironment, value::Value};

    type TestEnv = SimpleEnvironment<Value>;

    fn parse(yaml: &str) -> Result<RecipesConfig, serde_yaml::Error> {
        serde_yaml::from_str(yaml)
    }

    fn names(list: &[&str]) -> RecipesConfig {
        RecipesConfig::Chain(list.iter().map(|n| RecipeProviderEntry::named(n)).collect())
    }

    /// AC-4: `default` is the kind's default, as an absent key is.
    #[test]
    fn absent_and_default_mean_kind_default() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse("default")?, RecipesConfig::KindDefault);
        assert_eq!(parse("~")?, RecipesConfig::KindDefault);
        assert_eq!(RecipesConfig::default(), RecipesConfig::KindDefault);
        Ok(())
    }

    /// AC-2, AC-4: the trivial keywords are an empty chain.
    #[test]
    fn trivial_aliases_mean_an_empty_chain() -> Result<(), Box<dyn std::error::Error>> {
        for keyword in ["trivial", "none", "no_recipes", "[]"] {
            assert_eq!(
                parse(keyword)?,
                RecipesConfig::Chain(Vec::new()),
                "{keyword}"
            );
        }
        Ok(())
    }

    /// AC-4: an unknown keyword is still an error, naming what is accepted.
    #[test]
    fn unknown_keyword_is_a_parse_error() {
        let error = parse("bogus").expect_err("unknown keyword");
        let message = error.to_string();
        assert!(
            message.contains("bogus") && message.contains("trivial"),
            "{message}"
        );
    }

    #[test]
    fn trivial_is_not_a_list_entry() {
        for list in ["[trivial]", "[recipes_yaml, none]"] {
            assert!(parse(list).is_err(), "{list}");
        }
    }

    /// AC-12: a bare name and `{type: name}` are the same entry; arguments ride in the map form.
    #[test]
    fn bare_name_equals_type_map() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse("[manifest]")?, parse("[{type: manifest}]")?);
        let with_argument = parse("[{type: python, object: notes}]")?;
        assert_eq!(
            with_argument,
            RecipesConfig::Chain(vec![
                RecipeProviderEntry::named("python").with_argument("object", "notes")
            ])
        );
        assert!(
            parse("[{object: notes}]").is_err(),
            "a map entry needs a type"
        );
        Ok(())
    }

    /// AC-10: one canonical form: the kind default writes `default`, a chain writes a list (`[]`
    /// included), a bare entry stays bare.
    #[test]
    fn recipes_config_round_trips_canonically() -> Result<(), Box<dyn std::error::Error>> {
        for (input, canonical) in [
            ("default", "default"),
            ("trivial", "[]"),
            (
                "[recipes_yaml, {type: manifest}]",
                "- recipes_yaml\n- manifest",
            ),
            (
                "[{type: python, object: notes}]",
                "- type: python\n  object: notes",
            ),
        ] {
            let config = parse(input)?;
            let written = serde_yaml::to_string(&config)?;
            assert_eq!(written.trim(), canonical, "{input}");
            assert_eq!(parse(&written)?, config, "{input}");
        }
        Ok(())
    }

    fn factory() -> ChainedRecipeProviderFactory<TestEnv> {
        ChainedRecipeProviderFactory::new().chain(Box::new(core_recipe_provider_factory()))
    }

    #[test]
    fn default_entry_splices_the_default_list() -> Result<(), Error> {
        let default_list = vec![RecipeProviderEntry::named("recipes_yaml")];
        assert_eq!(
            expand_recipes(&names(&["default"]), &default_list)?,
            default_list
        );
        assert_eq!(
            expand_recipes(&RecipesConfig::KindDefault, &default_list)?,
            default_list
        );
        let chain = resolve_recipes(&RecipesConfig::KindDefault, &default_list, &factory())?;
        assert_eq!(chain.names(), vec!["recipes_yaml"]);
        Ok(())
    }

    /// A factory with one entry type, `convert`, that takes any arguments.
    fn convert_factory() -> ChainedRecipeProviderFactory<TestEnv> {
        ChainedRecipeProviderFactory::new().chain(Box::new(RecipeProviderTypeMap::new().with_provider_type(
            RecipeProviderTypeInfo::new("convert"),
            Box::new(|_entry| Ok(Arc::new(TrivialRecipeProvider) as Arc<dyn AsyncRecipeProvider<TestEnv>>)),
        )))
    }

    fn convert(ext: &str) -> RecipeProviderEntry {
        RecipeProviderEntry::named("convert").with_argument("ext", ext)
    }

    /// liquers-py-recipes AC-12: an identical entry listed twice is refused.
    #[test]
    fn expand_recipes_refuses_an_identical_entry() {
        let chain = RecipesConfig::Chain(vec![convert(".png"), convert(".png")]);
        let error = expand_recipes(&chain, &[]).expect_err("identical entries");
        assert_eq!(error.error_type, ErrorType::ConfigurationError);
        assert!(error.message.contains("convert") && error.message.contains(".png"), "{}", error.message);
    }

    /// liquers-py-recipes AC-12: one type with two argument sets makes two members.
    #[test]
    fn the_same_type_with_different_arguments_makes_two_members() -> Result<(), Error> {
        let chain = RecipesConfig::Chain(vec![convert(".png"), convert(".jpg")]);
        assert_eq!(expand_recipes(&chain, &[])?.len(), 2);
        let resolved = resolve_recipes(&chain, &[], &convert_factory())?;
        assert_eq!(resolved.len(), 2);
        Ok(())
    }

    /// liquers-py-recipes AC-12: a repeated type is named by position; a unique one by its type.
    #[test]
    fn repeated_type_members_are_named_by_position() -> Result<(), Error> {
        let factory = convert_factory().chain(Box::new(core_recipe_provider_factory()));
        let chain = RecipesConfig::Chain(vec![
            RecipeProviderEntry::named("recipes_yaml"),
            convert(".png"),
            convert(".jpg"),
        ]);
        let resolved = resolve_recipes(&chain, &[], &factory)?;
        assert_eq!(resolved.names(), vec!["recipes_yaml", "convert#1", "convert#2"]);
        Ok(())
    }

    #[test]
    fn duplicate_entry_is_refused() {
        let error =
            expand_recipes(&names(&["recipes_yaml", "recipes_yaml"]), &[]).expect_err("duplicate");
        assert_eq!(error.error_type, ErrorType::ConfigurationError);
        assert!(error.message.contains("recipes_yaml"));
    }

    #[test]
    fn unknown_entry_type_names_entry_position_and_known_types() {
        let error = resolve_recipes(&names(&["recipes_yaml", "nosuch"]), &[], &factory())
            .err()
            .expect("unknown type");
        assert_eq!(error.error_type, ErrorType::ConfigurationError);
        assert!(error.message.contains("'nosuch'"), "{}", error.message);
        assert!(error.message.contains("entry 1"), "{}", error.message);
        assert!(error.message.contains("recipes_yaml"), "{}", error.message);
    }

    #[test]
    fn unavailable_entry_type_names_the_reason() {
        let factory = factory().chain_first(Box::new(
            RecipeProviderTypeMap::<TestEnv>::new().with_provider_type(
                RecipeProviderTypeInfo::new("manifest").unavailable("enable the records feature"),
                Box::new(|_| {
                    Ok(Arc::new(TrivialRecipeProvider) as Arc<dyn AsyncRecipeProvider<TestEnv>>)
                }),
            ),
        ));
        let error = resolve_recipes(&names(&["manifest"]), &[], &factory)
            .err()
            .expect("unavailable");
        assert_eq!(error.error_type, ErrorType::ConfigurationError);
        assert!(
            error.message.contains("records feature"),
            "{}",
            error.message
        );
        assert!(error.message.contains("entry 0"), "{}", error.message);
    }

    #[test]
    fn earlier_factory_overrides_a_name() -> Result<(), Error> {
        let factory = factory().chain_first(Box::new(
            RecipeProviderTypeMap::<TestEnv>::new().with_provider_type(
                RecipeProviderTypeInfo::new("recipes_yaml").with_doc("override"),
                Box::new(|_| {
                    Ok(Arc::new(TrivialRecipeProvider) as Arc<dyn AsyncRecipeProvider<TestEnv>>)
                }),
            ),
        ));
        let types = factory.provider_types();
        assert_eq!(types.len(), 1);
        assert_eq!(types[0].doc, "override");
        Ok(())
    }

    #[test]
    fn empty_chain_resolves_nothing() -> Result<(), Error> {
        let chain = resolve_recipes(&RecipesConfig::Chain(Vec::new()), &[], &factory())?;
        assert!(chain.is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod recipe_version_tests {
    use super::{recipe_version, Recipe};

    fn recipe(query: &str) -> Recipe {
        Recipe::new(query.to_string(), String::new(), String::new()).expect("valid query")
    }

    /// recipe-tree AC-27: only a query that is just a filename declares a source.
    #[test]
    fn source_declaration_is_a_bare_filename() {
        assert!(recipe("body.glb").is_source_declaration());
        for query in ["-R/./body.glb", "make_text/r.txt", "-R/./a.glb/-/b.glb", "/body.glb"] {
            assert!(!recipe(query).is_source_declaration(), "{query}");
        }
        let mut with_link = recipe("body.glb");
        with_link.links.insert("x".into(), "-R/a".into());
        assert!(!with_link.is_source_declaration());
    }

    #[test]
    fn recipe_version_ignores_map_order() {
        let mut a = recipe("make_text/r.txt");
        let mut b = a.clone();
        for i in 0..32 {
            a.arguments.insert(format!("arg{i}"), serde_json::json!(i));
            a.links.insert(format!("link{i}"), format!("-R/x{i}.txt"));
        }
        for i in (0..32).rev() {
            b.arguments.insert(format!("arg{i}"), serde_json::json!(i));
            b.links.insert(format!("link{i}"), format!("-R/x{i}.txt"));
        }
        assert_eq!(recipe_version(Some(&a)), recipe_version(Some(&b)));
    }

    #[test]
    fn recipe_version_changes_with_query() {
        let a = recipe("make_text/upper/r.txt");
        let b = recipe("make_text/lower/r.txt");
        assert_ne!(recipe_version(Some(&a)), recipe_version(Some(&b)));
        assert!(!recipe_version(Some(&a)).is_unknown());
    }

    #[test]
    fn recipe_version_counts_every_declared_field() {
        let base = recipe("make_text/r.txt");
        let v = recipe_version(Some(&base));
        let mut titled = base.clone();
        titled.title = "A title".to_string();
        assert_ne!(recipe_version(Some(&titled)), v, "title");
        let mut volatile = base.clone();
        volatile.volatile = true;
        assert_ne!(recipe_version(Some(&volatile)), v, "volatile");
        let mut stored = base.clone();
        stored.stored = Some(false);
        assert_ne!(recipe_version(Some(&stored)), v, "stored");
        let mut cwd = base.clone();
        cwd.cwd = Some("data".to_string());
        assert_ne!(recipe_version(Some(&cwd)), v, "cwd");
    }

    #[test]
    fn recipe_version_ignores_derived_fields() {
        let base = recipe("make_text/r.txt");
        let mut flagged = base.clone();
        flagged.has_circular_dependencies = true;
        flagged.circular_dependency_key = Some(crate::query::Key::new());
        assert_eq!(recipe_version(Some(&flagged)), recipe_version(Some(&base)));
    }

    #[test]
    fn removed_recipe_has_its_own_version() {
        let none = recipe_version(None);
        assert!(!none.is_unknown());
        assert_ne!(none, recipe_version(Some(&Recipe::default())));
    }
}
