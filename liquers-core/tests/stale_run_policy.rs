//! The stale-run policy: a recipe or input change that reaches a running keyed asset supersedes
//! the run, which is cancelled inside the manager's cancel time window and detached after it.
//! Design: `specs/design/cancel-superseded-evaluations/` (Phase 3, AC-1 to AC-11).
//!
//! Timing is never asserted. Each test fixes the policy through the window: zero always detaches,
//! an hour always cancels. Commands are gated, so the test decides the order of events. The
//! runtime is multi-threaded: a synchronous command blocks its worker while it runs.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use liquers_core::{
    assets::{AssetManager, AssetRef},
    command_metadata::{ArgumentInfo, CommandKey},
    commands::CommandRegistry,
    context::{Context, EnvRef, Environment, GenericEnvironment},
    environment_builder::{AssetManagerKind, AssetManagerOptions, EnvironmentBuilder, Inline, Queued},
    error::Error,
    metadata::{ExpiryCause, ExpiryReason, MetadataRecord, Status},
    parse::{parse_key, parse_query},
    query::Key,
    recipes::{DefaultRecipeProvider, Recipe, RecipeList},
    state::State,
    store::{AsyncMemoryStore, AsyncStore},
    value::Value,
};

type Env<K> = GenericEnvironment<Value, (), K>;

const ALWAYS_CANCEL: Duration = Duration::from_secs(3600);
const ALWAYS_DETACH: Duration = Duration::ZERO;

/// Fail fast instead of hanging.
async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("did not finish within 20 s")
}

/// Which gated commands have started, and which gates are open. Named by the command's tag.
#[derive(Default)]
struct Gates {
    started: Mutex<HashSet<String>>,
    open: Mutex<HashSet<String>>,
}

impl Gates {
    fn start(&self, tag: &str) {
        self.started.lock().unwrap().insert(tag.to_string());
    }
    fn has_started(&self, tag: &str) -> bool {
        self.started.lock().unwrap().contains(tag)
    }
    fn open(&self, tag: &str) {
        self.open.lock().unwrap().insert(tag.to_string());
    }
    fn is_open(&self, tag: &str) -> bool {
        self.open.lock().unwrap().contains(tag)
    }
    async fn wait_started(&self, tag: &str) {
        within(async {
            while !self.has_started(tag) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
    }
}

/// Block until `tag`'s gate opens; with `cooperative`, stop early once cancelled.
fn wait_gate<E: Environment>(gates: &Gates, tag: &str, context: &Context<E>, cooperative: bool) {
    // A failed test never opens some gates: give up after a while so the runtime can shut down.
    let deadline = std::time::Instant::now() + Duration::from_secs(25);
    while !gates.is_open(tag) && std::time::Instant::now() < deadline {
        if cooperative && context.is_cancelled() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `slow-<tag>`: polls for cancellation until its gate opens, returns `"slow <tag>"`.
/// `stubborn-<tag>`: the same, but never polls. `slow_upper`: upper-cases its input after the
/// gate `upper`. `late_read`: waits at the gate `late`, *then* reads `data/c.txt`.
fn register<K: AssetManagerKind>(cr: &mut CommandRegistry<Env<K>>, gates: Arc<Gates>) -> Result<(), Error> {
    let g = gates.clone();
    cr.register_command(CommandKey::new_name("slow"), move |_, args, context: Context<Env<K>>| {
        let tag: String = args.get(0, "tag")?;
        g.start(&tag);
        wait_gate(&g, &tag, &context, true);
        Ok(Value::from(format!("slow {tag}")))
    })?
    .with_argument(ArgumentInfo::string_argument("tag"));
    let g = gates.clone();
    cr.register_command(CommandKey::new_name("stubborn"), move |_, args, context: Context<Env<K>>| {
        let tag: String = args.get(0, "tag")?;
        g.start(&tag);
        wait_gate(&g, &tag, &context, false);
        Ok(Value::from(format!("stubborn {tag}")))
    })?
    .with_argument(ArgumentInfo::string_argument("tag"));
    let g = gates.clone();
    cr.register_command(CommandKey::new_name("slow_upper"), move |state, _, context: Context<Env<K>>| {
        let input = state.try_into_string()?;
        g.start("upper");
        wait_gate(&g, "upper", &context, true);
        Ok(Value::from(input.to_uppercase()))
    })?;
    let g = gates;
    cr.register_async_command(CommandKey::new_name("late_read"), move |_, _, context: Context<Env<K>>| {
        let g = g.clone();
        Box::pin(async move {
            g.start("late");
            while !g.is_open("late") {
                if context.is_cancelled() {
                    return Ok(Value::from("cancelled"));
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let c = context.evaluate(&parse_query("-R/data/c.txt")?).await?;
            let state = context.wait_for_dependency(&c).await?;
            Ok(Value::from(format!("late {}", state.try_into_string()?)))
        })
    })?;
    Ok(())
}

fn recipes_yaml(recipes: &[&str]) -> Vec<u8> {
    let mut rl = RecipeList::new();
    for q in recipes {
        rl.add_recipe(Recipe::new(q.to_string(), "Recipe".to_string(), String::new()).unwrap());
    }
    serde_yaml::to_string(&rl).unwrap().into_bytes()
}

/// An environment of kind `K` over a memory store holding `recipes` in the root `recipes.yaml`,
/// `data/c.txt` = `a`, and the gated commands.
async fn env<K: AssetManagerKind>(
    options: AssetManagerOptions,
    recipes: &[&str],
    gates: Arc<Gates>,
) -> Result<EnvRef<Env<K>>, Box<dyn std::error::Error>> {
    let store = AsyncMemoryStore::new(&Key::new());
    store.set(&parse_key("recipes.yaml")?, &recipes_yaml(recipes), &MetadataRecord::new().into()).await?;
    let mut source = MetadataRecord::new();
    source.with_status(Status::Source);
    store.set(&parse_key("data/c.txt")?, b"a", &source.into()).await?;
    let mut builder = EnvironmentBuilder::<Value, (), K>::new()
        .with_asset_manager_options(options)
        .with_async_store(Arc::new(store))
        .with_recipe_provider(Arc::new(DefaultRecipeProvider::new()));
    register(&mut builder.command_registry, gates)?;
    Ok(builder.build()?)
}

fn window(window: Duration) -> AssetManagerOptions {
    AssetManagerOptions::default().with_stale_run_cancel_window(window)
}

fn yaml_metadata() -> MetadataRecord {
    MetadataRecord {
        type_identifier: "Text".to_string(),
        type_name: "text".to_string(),
        data_format: Some("txt".to_string()),
        ..Default::default()
    }
}

/// Rewrite the root `recipes.yaml` through the asset manager, as an editor does.
async fn write_recipes<E: Environment>(envref: &EnvRef<E>, recipes: &[&str]) -> Result<(), Error> {
    envref
        .get_asset_manager()
        .set_binary(&parse_key("recipes.yaml")?, &recipes_yaml(recipes), yaml_metadata())
        .await
}

async fn wait_status<E: Environment>(asset: &AssetRef<E>, status: Status) {
    within(async {
        while asset.status().await != status {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
}

async fn value_of<E: Environment<Value = Value>>(envref: &EnvRef<E>, key: &Key) -> Result<String, Box<dyn std::error::Error>> {
    let asset = envref.get_asset_manager().get(key).await?;
    Ok(within(asset.get()).await?.try_into_string()?)
}

/// The stored bytes of `key`, as text, and the stored status.
async fn stored<E: Environment>(envref: &EnvRef<E>, key: &Key) -> Option<(String, Status)> {
    let (bytes, metadata) = envref.get_async_store().get(key).await.ok()?;
    Some((String::from_utf8_lossy(&bytes).to_string(), metadata.status()))
}

/// The mapped asset of `key` (no evaluation).
fn mapped<E: Environment>(envref: &EnvRef<E>, key: &Key) -> Option<AssetRef<E>> {
    envref.get_asset_manager().lookup_key_asset(key)
}

fn stale_reason(reason: Option<ExpiryReason>) -> bool {
    matches!(
        reason,
        Some(ExpiryReason::Direct { cause: ExpiryCause::StaleDependency { .. } })
    )
}

/// Start `out.txt` = `<recipe>` and wait for its command `tag` to start.
async fn start_out<E: Environment>(envref: &EnvRef<E>, gates: &Gates, tag: &str) -> Result<AssetRef<E>, Box<dyn std::error::Error>> {
    let asset = envref.get_asset_manager().get(&parse_key("out.txt")?).await?;
    gates.wait_started(tag).await;
    Ok(asset)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale01_recipe_change_cancels_a_young_run() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_CANCEL), &["slow-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let old = start_out(&envref, &gates, "30").await?;

    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    wait_status(&old, Status::Cancelled).await;
    assert!(mapped(&envref, &out).map(|a| a.id()) != Some(old.id()), "the old run is unmapped");

    gates.open("40");
    assert_eq!(value_of(&envref, &out).await?, "slow 40");
    assert_ne!(mapped(&envref, &out).map(|a| a.id()), Some(old.id()));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale02_a_job_not_started_runs_the_current_recipe() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let options = window(ALWAYS_DETACH).with_job_capacity(1);
    let envref = env::<Queued>(options, &["slow-30/out.txt", "slow-hold/hold.txt"], gates.clone()).await?;
    let am = envref.get_asset_manager();
    let _hold = am.get(&parse_key("hold.txt")?).await?;
    gates.wait_started("hold").await;
    let old = am.get(&parse_key("out.txt")?).await?;
    wait_status(&old, Status::Submitted).await;

    write_recipes(&envref, &["slow-40/out.txt", "slow-hold/hold.txt"]).await?;
    assert_eq!(old.status().await, Status::Submitted, "a waiting job keeps its place");

    gates.open("hold");
    gates.open("30");
    gates.open("40");
    assert_eq!(within(old.get()).await?.try_into_string()?, "slow 40", "it reads the current recipe");
    assert!(!gates.has_started("30"), "the old recipe's command never ran");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale03_an_old_run_is_detached_and_ends_expired() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_DETACH), &["slow-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let old = start_out(&envref, &gates, "30").await?;

    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    assert!(mapped(&envref, &out).map(|a| a.id()) != Some(old.id()), "unmapped");
    assert_eq!(old.status().await, Status::Processing, "detached, still running");

    gates.open("30");
    wait_status(&old, Status::Expired).await;
    assert!(stale_reason(old.get_metadata().await?.expiry_reason()));
    let value = old.poll_state_any_status().await.map(|s| s.try_into_string());
    assert_eq!(value.transpose()?.as_deref(), Some("slow 30"), "its holder can read it");
    assert!(
        stored(&envref, &out).await.map(|(v, _)| v != "slow 30").unwrap_or(true),
        "a detached run writes nothing"
    );

    gates.open("40");
    assert_eq!(value_of(&envref, &out).await?, "slow 40");
    within(async {
        while stored(&envref, &out).await.map(|(_, s)| s) != Some(Status::Ready) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(stored(&envref, &out).await.map(|(v, _)| v).as_deref(), Some("slow 40"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale04_a_further_change_cancels_the_newer_stale_run() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_DETACH), &["slow-30/out.txt"], gates.clone()).await?;
    let first = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    let second = start_out(&envref, &gates, "40").await?;
    assert_ne!(first.id(), second.id());

    write_recipes(&envref, &["slow-50/out.txt"]).await?;
    wait_status(&second, Status::Cancelled).await;
    assert_eq!(first.status().await, Status::Processing, "the older detached run keeps going");

    gates.open("50");
    assert_eq!(value_of(&envref, &parse_key("out.txt")?).await?, "slow 50");
    gates.open("30");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale05_a_ready_result_cancels_the_detached_run() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_DETACH), &["slow-30/out.txt"], gates.clone()).await?;
    let old = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;

    gates.open("40");
    assert_eq!(value_of(&envref, &parse_key("out.txt")?).await?, "slow 40");
    wait_status(&old, Status::Cancelled).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale06_set_cancels_the_detached_run() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_DETACH), &["slow-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let old = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    assert_eq!(old.status().await, Status::Processing, "detached");

    envref
        .get_asset_manager()
        .set_state(&out, State::new().with_data(Value::from("set by hand")))
        .await?;
    wait_status(&old, Status::Cancelled).await;
    gates.open("40");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale07_a_late_detached_result_changes_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_DETACH), &["stubborn-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let old = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;

    gates.open("40");
    assert_eq!(value_of(&envref, &out).await?, "slow 40");
    wait_status(&old, Status::Cancelled).await;
    let current = mapped(&envref, &out).map(|a| a.id());
    within(async {
        while stored(&envref, &out).await.map(|(_, s)| s) != Some(Status::Ready) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    gates.open("30");
    // Let the stubborn command return and its late result be discarded.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(old.status().await, Status::Cancelled);
    assert_eq!(mapped(&envref, &out).map(|a| a.id()), current, "the map entry is unchanged");
    assert_eq!(
        stored(&envref, &out).await,
        Some(("slow 40".to_string(), Status::Ready)),
        "the store keeps the valid result"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale08_the_window_comes_from_the_configuration() -> Result<(), Box<dyn std::error::Error>> {
    // Detach, from the `assets:` YAML.
    let options: AssetManagerOptions = serde_yaml::from_str("stale_run_cancel_window_ms: 0")?;
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(options, &["slow-30/out.txt"], gates.clone()).await?;
    let old = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    assert_eq!(old.status().await, Status::Processing, "window 0 detaches");
    gates.open("30");
    gates.open("40");
    wait_status(&old, Status::Expired).await;

    // The default window (10 s) cancels a run that started just now.
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(AssetManagerOptions::default(), &["slow-30/out.txt"], gates.clone()).await?;
    let old = start_out(&envref, &gates, "30").await?;
    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    wait_status(&old, Status::Cancelled).await;
    gates.open("40");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale09_inline_manager_supersedes_too() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Inline>(window(ALWAYS_CANCEL), &["slow-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let running = {
        let envref = envref.clone();
        let out = out.clone();
        tokio::spawn(async move {
            let asset = envref.get_asset_manager().get(&out).await?;
            let _ = asset.get().await;
            Ok::<_, Error>(asset)
        })
    };
    gates.wait_started("30").await;
    let old = mapped(&envref, &out).expect("the inline run is mapped");

    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    wait_status(&old, Status::Cancelled).await;
    let _ = within(running).await;

    gates.open("40");
    assert_eq!(value_of(&envref, &out).await?, "slow 40");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale10_an_input_change_supersedes_a_running_dependent() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_CANCEL), &["-R/data/c.txt/-/slow_upper/p.txt"], gates.clone()).await?;
    let p = parse_key("p.txt")?;
    let old = envref.get_asset_manager().get(&p).await?;
    gates.wait_started("upper").await;

    envref
        .get_asset_manager()
        .set_state(&parse_key("data/c.txt")?, State::new().with_data(Value::from("b")))
        .await?;
    wait_status(&old, Status::Cancelled).await;

    gates.open("upper");
    assert_eq!(value_of(&envref, &p).await?, "B");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale11_an_unread_dependency_does_not_supersede() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_CANCEL), &["late_read/q.txt"], gates.clone()).await?;
    let am = envref.get_asset_manager();
    let q = parse_key("q.txt")?;
    // A first, complete run leaves the edge `data/c.txt -> q.txt`.
    gates.open("late");
    assert_eq!(value_of(&envref, &q).await?, "late a");

    // Re-run q.txt and hold it at the gate, before it reads data/c.txt.
    am.remove(&q).await?;
    gates.open.lock().unwrap().clear();
    gates.started.lock().unwrap().clear();
    let run = am.get(&q).await?;
    gates.wait_started("late").await;
    am.set_state(&parse_key("data/c.txt")?, State::new().with_data(Value::from("b")))
        .await?;
    assert_eq!(mapped(&envref, &q).map(|a| a.id()), Some(run.id()), "not superseded");

    gates.open("late");
    assert_eq!(within(run.get()).await?.try_into_string()?, "late b");
    assert_eq!(run.status().await, Status::Ready);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn stale12_a_cancelled_command_that_never_polls_is_discarded() -> Result<(), Box<dyn std::error::Error>> {
    let gates = Arc::new(Gates::default());
    let envref = env::<Queued>(window(ALWAYS_CANCEL), &["stubborn-30/out.txt"], gates.clone()).await?;
    let out = parse_key("out.txt")?;
    let old = start_out(&envref, &gates, "30").await?;

    write_recipes(&envref, &["slow-40/out.txt"]).await?;
    assert_eq!(old.status().await, Status::Cancelled, "cancelled before the command returns");
    gates.open("30");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(old.status().await, Status::Cancelled);
    assert!(
        stored(&envref, &out).await.map(|(v, _)| v != "stubborn 30").unwrap_or(true),
        "the late result is not stored"
    );
    gates.open("40");
    assert_eq!(value_of(&envref, &out).await?, "slow 40");
    Ok(())
}
