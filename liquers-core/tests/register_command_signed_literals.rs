//! `register_command!` accepts negative numeric literals: slider and range bounds, default values
//! and enum values (`REGISTER-COMMAND-REJECTS-NEGATIVE-NUMERIC-LITERALS`, design
//! `specs/design/register-command-signed-literals/`).
//!
//! A Rust literal has no sign, so `-3.0` reaches the macro as the tokens `-` and `3.0`. Each test
//! here would fail to *compile* before the fix.

use liquers_core::{
    command_metadata::{ArgumentGUIInfo, ArgumentInfo, CommandKey, CommandParameterValue},
    context::{Context, SimpleEnvironment},
    error::Error,
    state::State,
    value::Value,
};
use liquers_macro::*;

type CommandEnvironment = SimpleEnvironment<Value>;

fn argument(env: &SimpleEnvironment<Value>, command: &str, name: &str) -> ArgumentInfo {
    let metadata = env
        .command_registry
        .command_metadata_registry
        .get(CommandKey::new_name(command))
        .expect("command is registered");
    metadata
        .arguments
        .iter()
        .find(|a| a.name == name)
        .expect("argument is declared")
        .clone()
}

fn shift(_state: &State<Value>, offset: f64) -> Result<Value, Error> {
    Ok(Value::from(offset))
}

fn tilt(_state: &State<Value>, angle: i64) -> Result<Value, Error> {
    Ok(Value::from(angle))
}

fn clamp(_state: &State<Value>, low: i64) -> Result<Value, Error> {
    Ok(Value::from(low))
}

fn level(_state: &State<Value>, gain: i64) -> Result<Value, Error> {
    Ok(Value::from(gain))
}

// AC-1: FloatSlider with a negative minimum compiles and keeps its sign; so does a negative default.
#[test]
fn float_slider_accepts_negative_bounds_and_default() {
    let mut env = SimpleEnvironment::<Value>::new();
    let cr = &mut env.command_registry;
    register_command!(cr,
        fn shift(state, offset: f64 = -1.5 (gui: FloatSlider(-3.0, 3.0, 0.05))) -> result
    )
    .unwrap();
    let arg = argument(&env, "shift", "offset");
    assert_eq!(
        arg.gui_info,
        ArgumentGUIInfo::FloatSlider {
            min: -3.0,
            max: 3.0,
            step: 0.05,
            strict: false
        }
    );
    assert_eq!(
        arg.default,
        CommandParameterValue::Value(serde_json::json!(-1.5))
    );
}

// AC-2: IntegerSlider and IntegerRange with negative bounds; a negative integer default.
#[test]
fn integer_slider_and_range_accept_negative_bounds() {
    let mut env = SimpleEnvironment::<Value>::new();
    let cr = &mut env.command_registry;
    register_command!(cr,
        fn tilt(state, angle: i64 = -5 (gui: IntegerSlider(-10, 10, 1))) -> result
    )
    .unwrap();
    register_command!(cr,
        fn clamp(state, low: i64 = 0 (gui: IntegerRange(-100, -1))) -> result
    )
    .unwrap();
    let tilt = argument(&env, "tilt", "angle");
    assert_eq!(
        tilt.gui_info,
        ArgumentGUIInfo::IntegerSlider {
            min: -10,
            max: 10,
            step: 1,
            strict: false
        }
    );
    assert_eq!(
        tilt.default,
        CommandParameterValue::Value(serde_json::json!(-5))
    );
    assert_eq!(
        argument(&env, "clamp", "low").gui_info,
        ArgumentGUIInfo::IntegerRange { min: -100, max: -1, strict: false }
    );
}

// AC-3: an integer literal is accepted where a float is expected.
#[test]
fn float_slider_accepts_integer_literals() {
    let mut env = SimpleEnvironment::<Value>::new();
    let cr = &mut env.command_registry;
    register_command!(cr,
        fn shift(state, offset: f64 = 0.0 (gui: FloatSlider(-3, 3, 1))) -> result
    )
    .unwrap();
    assert_eq!(
        argument(&env, "shift", "offset").gui_info,
        ArgumentGUIInfo::FloatSlider {
            min: -3.0,
            max: 3.0,
            step: 1.0,
            strict: false
        }
    );
}

// AC-4: enum values may be negative.
#[test]
fn enum_values_accept_negative_numbers() {
    let mut env = SimpleEnvironment::<Value>::new();
    let cr = &mut env.command_registry;
    register_command!(cr,
        fn level(state, gain: i64 = "quiet" (enum(type: int): {"quiet" => -6, "loud" => 6})) -> result
    )
    .unwrap();
    let arg = argument(&env, "level", "gain");
    let json = serde_json::to_value(&arg.argument_type)
        .unwrap()
        .to_string();
    assert!(json.contains("-6"), "enum keeps the negative value: {json}");
}
