//! The range of a GUI hint (`IntegerRange`, `IntegerSlider`, `FloatSlider`) is read by editors only:
//! the planner never checks it, strict or not, and a value outside it reaches the command, which
//! decides what it means (design `specs/design/slider-range-enforcement/`, AC-1).
//!
//! A range the planner does check would belong on the argument type
//! (`ARGUMENT-TYPES-HAVE-NO-VALUE-RANGE`); this test keeps a GUI range from turning into one by
//! accident.

use liquers_core::{
    context::{Context, Environment, SimpleEnvironment},
    error::Error,
    interpreter::{evaluate, evaluate_pipeline},
    pipeline::Pipeline,
    query::Key,
    recipes::DefaultRecipeProvider,
    state::State,
    store::AsyncMemoryStore,
    value::Value,
};
use liquers_macro::register_command;
use serde_json::json;

type CommandEnvironment = SimpleEnvironment<Value>;
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn shift(_state: &State<Value>, offset: f64) -> Result<Value, Error> {
    Ok(Value::from(offset))
}

fn sample(_state: &State<Value>, fraction: f64) -> Result<Value, Error> {
    Ok(Value::from(fraction))
}

fn times(_state: &State<Value>, n: i64) -> Result<Value, Error> {
    Ok(Value::from(n))
}

fn make_env() -> Result<CommandEnvironment, Error> {
    let mut env = CommandEnvironment::new();
    let cr = &mut env.command_registry;
    register_command!(cr,
        fn shift(state, offset: f64 = 0.0 (gui: FloatSlider(-3.0, 3.0, 0.05))) -> result
    )?;
    register_command!(cr,
        fn sample(state, fraction: f64 = 0.1 (gui: FloatSlider(0.0, 1.0, 0.01, strict))) -> result
    )?;
    register_command!(cr,
        fn times(state, n: i64 = 2 (gui: IntegerSlider(1, 10, 1, strict))) -> result
    )?;
    env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
    env.with_recipe_provider(Box::new(DefaultRecipeProvider::new()));
    Ok(env)
}

#[tokio::test]
async fn gui_range_is_not_checked_by_the_planner_in_a_query() -> TestResult {
    let envref = make_env()?.to_ref();
    for (query, expected) in [
        ("shift-7.5", Value::from(7.5)),
        ("sample-1.5", Value::from(1.5)),
        ("times-50", Value::from(50_i64)),
        ("times-0", Value::from(0_i64)),
    ] {
        let state = evaluate(envref.clone(), query, None).await?;
        assert_eq!(*state.value()?, expected, "{query}");
    }
    Ok(())
}

#[tokio::test]
async fn gui_range_is_not_checked_by_the_planner_in_a_pipeline() -> TestResult {
    let envref = make_env()?.to_ref();
    for (pipeline, expected) in [
        (json!([{"action": "sample", "arguments": {"fraction": 2.5}}]), Value::from(2.5)),
        (json!([{"action": "sample", "arguments": {"fraction": -0.25}}]), Value::from(-0.25)),
        (json!([{"action": "times", "arguments": {"n": 99}}]), Value::from(99_i64)),
    ] {
        let p = Pipeline::from_json(&pipeline)?;
        let state = evaluate_pipeline(envref.clone(), &p, None).await?;
        assert_eq!(*state.value()?, expected, "{pipeline}");
    }
    Ok(())
}

#[test]
fn strict_is_read_from_the_declaration() -> TestResult {
    let env = make_env()?;
    let cmr = &env.command_registry.command_metadata_registry;
    let gui = |command: &str| {
        cmr.get(liquers_core::command_metadata::CommandKey::new_name(command))
            .map(|m| m.arguments[0].gui_info.is_strict())
    };
    assert_eq!(gui("shift"), Some(false));
    assert_eq!(gui("sample"), Some(true));
    assert_eq!(gui("times"), Some(true));
    Ok(())
}
