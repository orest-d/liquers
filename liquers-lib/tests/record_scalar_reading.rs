//! Phase 3 §5.5 / Phase 4 Step 5.3 — scalar reading through `ValueExtension`'s hooks.
//!
//! A view with exactly one row and one payload column reads as that cell
//! (`specs/design/record-streams/phase2-architecture.md` §"A view as a value"); anything else
//! refuses, naming the shape it actually has.

#![cfg(feature = "records")]

use std::convert::TryFrom;
use std::sync::Arc;

use liquers_core::query::Key;
use liquers_core::store::{AsyncMemoryStore, AsyncStore};
use liquers_core::value::ValueInterface;
use liquers_core::{
    context::{Context, Environment},
    error::Error,
    metadata::Metadata,
    parse::parse_key,
};
use liquers_macro::register_command;
use liquers_records::{
    Buffer, Column, FieldSchema, FieldType, FieldValue, KeyRole, RecordBatch, RecordSchema,
    RecordView,
};

use liquers_lib::environment::{CommandRegistryAccess, DefaultEnvironment};
use liquers_lib::value::{ExtValueInterface, Value};

type CommandEnvironment = DefaultEnvironment<Value>;

fn one_row_one_column_batch() -> Result<RecordBatch, Box<dyn std::error::Error>> {
    let schema = Arc::new(RecordSchema::new(vec![FieldSchema::new(
        "value",
        FieldType::Int,
    )])?);
    let column = Column::Int {
        validity: None,
        values: Buffer::from_slice(&[42i64]),
    };
    Ok(RecordBatch::new(schema, vec![column], None, None, vec![])?)
}

fn one_row_one_float_column_batch(value: f64) -> Result<RecordBatch, Box<dyn std::error::Error>> {
    let schema = Arc::new(RecordSchema::new(vec![FieldSchema::new(
        "price",
        FieldType::Float,
    )])?);
    let column = Column::Float {
        validity: None,
        values: Buffer::from_slice(&[value]),
    };
    Ok(RecordBatch::new(schema, vec![column], None, None, vec![])?)
}

fn two_row_batch() -> Result<RecordBatch, Box<dyn std::error::Error>> {
    let schema = Arc::new(RecordSchema::new(vec![FieldSchema::new(
        "value",
        FieldType::Int,
    )])?);
    let column = Column::Int {
        validity: None,
        values: Buffer::from_slice(&[1i64, 2]),
    };
    Ok(RecordBatch::new(schema, vec![column], None, None, vec![])?)
}

#[test]
fn single_cell_view_reads_as_a_scalar() -> Result<(), Box<dyn std::error::Error>> {
    let batch = one_row_one_column_batch()?;
    assert_eq!(batch.value(0, 0)?, FieldValue::Int(42));
    Ok(())
}

/// `single_cell` is also reachable through `ValueExtension`'s hooks, not just directly on the
/// `RecordBatch` — this is the path a linked command argument actually uses.
#[test]
fn single_cell_view_reads_as_a_scalar_through_the_value_hooks(
) -> Result<(), Box<dyn std::error::Error>> {
    let batch = one_row_one_column_batch()?;
    let view: Arc<dyn RecordView> = Arc::new(batch);
    let value = Value::from_record_view(view);

    // The cell reads as the base value `I64(42)` would: as `i64`, and as `f64` through the base
    // value's own (lossy) widening — and not as `i32`, which the base `I64` refuses too.
    assert_eq!(value.try_into_i64()?, 42);
    assert_eq!(i64::try_from(value.clone())?, 42);
    assert_eq!(value.try_into_f64()?, 42.0);
    assert_eq!(f64::try_from(value.clone())?, 42.0);
    let base = liquers_lib::value::SimpleValue::I64 { value: 42 };
    assert_eq!(value.try_into_i32().is_err(), base.try_into_i32().is_err());
    Ok(())
}

/// A single-cell `Float` view answers `try_into_f64`, and refuses `try_into_i32`/`try_into_bool`,
/// exactly as the base value `F64(3.5)` does.
#[test]
fn single_float_cell_answers_f64_and_refuses_mismatched_hooks(
) -> Result<(), Box<dyn std::error::Error>> {
    let batch = one_row_one_float_column_batch(3.5)?;
    let view: Arc<dyn RecordView> = Arc::new(batch);
    let value = Value::from_record_view(view);

    assert_eq!(value.try_into_f64()?, 3.5);
    assert!(value.try_into_i32().is_err());
    assert!(value.try_into_bool().is_err());
    Ok(())
}

/// AC-6 of `specs/design/value-to-json-non-finite-float/`: a single NaN cell is refused as JSON
/// (a `ConversionError`), not a panic.
#[test]
fn single_nan_float_cell_refuses_json_conversion() -> Result<(), Box<dyn std::error::Error>> {
    let batch = one_row_one_float_column_batch(f64::NAN)?;
    let view: Arc<dyn RecordView> = Arc::new(batch);
    let value = Value::from_record_view(view);

    match value.try_into_json_value() {
        Err(e) => assert_eq!(
            e.error_type,
            liquers_core::error::ErrorType::ConversionError
        ),
        Ok(json) => panic!("a NaN cell converted to {json}"),
    }
    Ok(())
}

/// A multi-row view is not a scalar shape, and both ways of asking for a scalar out of it —
/// `ValueInterface::try_into_f64` and the `TryFrom` path a linked argument binds through — refuse
/// with an error naming that shape.
#[test]
fn multi_row_view_refuses_scalar_read_naming_its_shape() -> Result<(), Box<dyn std::error::Error>> {
    let batch = two_row_batch()?;
    let view: Arc<dyn RecordView> = Arc::new(batch);

    let payload_columns = view.schema().payload_fields().len();
    let is_scalar_shape = view.len() == 1 && payload_columns == 1;
    assert!(
        !is_scalar_shape,
        "a 2-row, 1-column view is not a scalar shape"
    );

    let value = Value::from_record_view(view);

    let via_interface = value.try_into_f64();
    let message = via_interface
        .as_ref()
        .expect_err("a 2-row view has no single cell to read")
        .to_string();
    assert!(
        message.contains('2') && message.contains('1'),
        "error should name the shape: {message}"
    );

    let via_try_from = f64::try_from(value);
    let message = via_try_from
        .as_ref()
        .expect_err("f64::try_from must refuse the same shape")
        .to_string();
    assert!(
        message.contains('2') && message.contains('1'),
        "error should name the shape: {message}"
    );
    Ok(())
}

fn price_view() -> Result<Value, Error> {
    let batch = one_row_one_float_column_batch(3.5)
        .map_err(|e| Error::general_error(format!("test fixture batch: {e}")))?;
    let view: Arc<dyn RecordView> = Arc::new(batch);
    Ok(Value::from_record_view(view))
}

fn record_price(price: f64) -> Result<Value, Error> {
    Ok(Value::from(price))
}

fn make_env(
    store: AsyncMemoryStore,
) -> Result<liquers_core::context::EnvRef<CommandEnvironment>, Error> {
    let mut env = DefaultEnvironment::<Value>::new();
    {
        let cr = env.get_mut_command_registry();
        register_command!(cr, fn price_view() -> result)?;
        register_command!(cr, fn record_price(price: f64) -> result)?;
    }
    // `DefaultEnvironment::new()` already installs a store-backed recipe provider
    // (`liquers_lib::environment::LibKind`), so no explicit `with_recipe_provider` call is
    // needed here — see `liquers-lib/tests/environment_defaults.rs`.
    env.with_async_store(Box::new(store));
    Ok(env.to_ref())
}

/// Contract (phase2-architecture.md, §"A view as a value"): once
/// `EXTENDED-VALUES-CANNOT-BIND-TO-SCALAR-ARGUMENTS` is fixed (Step 0.1) and `RecordView` answers
/// the scalar hooks (Step 5.3), a recipe's `links:` can bind a one-cell view query into an `f64`
/// command argument exactly as a plain numeric value would.
#[tokio::test]
async fn record_cell_binds_to_an_f64_command_argument_through_a_link(
) -> Result<(), Box<dyn std::error::Error>> {
    let store = AsyncMemoryStore::new(&Key::new());
    store
        .set(
            &parse_key("data/recipes.yaml")?,
            br#"recipes:
  - query: "record_price/result.txt"
    links:
      price: "price_view"
"#,
            &Metadata::new(),
        )
        .await?;
    let envref = make_env(store)?;

    let asset = envref.evaluate("-R/data/result.txt").await?;
    let state = asset.get().await?;
    assert_eq!(state.value()?.try_into_f64()?, 3.5);
    Ok(())
}

/// A `RecordSource` refuses every scalar hook outright, even one wrapping a single-cell view —
/// scalar reading is a `RecordView` capability only (phase2-architecture.md §"A view as a
/// value" is about views, never sources).
#[test]
fn record_source_refuses_scalar_reads() -> Result<(), Box<dyn std::error::Error>> {
    use liquers_records::InMemorySource;

    let batch = one_row_one_column_batch()?;
    let view: Arc<dyn RecordView> = Arc::new(batch);
    let source: Arc<dyn liquers_records::RecordSource> = Arc::new(InMemorySource::new(vec![view]));
    let value = Value::from_record_source(source);

    assert!(value.try_into_i32().is_err());
    assert!(value.try_into_i64().is_err());
    assert!(value.try_into_f64().is_err());
    assert!(value.try_into_bool().is_err());
    assert!(value.try_into_string().is_err());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// `try_into_json_value` and the `_option` hooks
// ---------------------------------------------------------------------------------------------

fn one_null_int_cell_batch() -> Result<RecordBatch, Box<dyn std::error::Error>> {
    let schema = Arc::new(RecordSchema::new(vec![FieldSchema::new(
        "value",
        FieldType::Int,
    )])?);
    let column = Column::Int {
        validity: Some(liquers_records::Bitmap::from_bytes(&[0b0], 1)),
        values: Buffer::from_slice(&[0i64]),
    };
    Ok(RecordBatch::new(schema, vec![column], None, None, vec![])?)
}

/// phase2-architecture.md §"A view as a value": "`try_into_json_value` gives the scalar for a
/// single cell" — the cell's base value's own JSON.
#[test]
fn single_cell_view_reads_as_its_json_scalar() -> Result<(), Box<dyn std::error::Error>> {
    let value = Value::from_record_view(Arc::new(one_row_one_float_column_batch(3.5)?));
    assert_eq!(value.try_into_json_value()?, serde_json::json!(3.5));

    let null = Value::from_record_view(Arc::new(one_null_int_cell_batch()?));
    assert_eq!(null.try_into_json_value()?, serde_json::Value::Null);
    Ok(())
}

/// With no payload column the `Id` is the value — also when the `Source` column is kept beside it
/// (as `select_columns` keeps both): the JSON conversion agrees with `RecordView::single_cell`.
#[test]
fn id_and_source_only_row_reads_as_its_json_id() -> Result<(), Box<dyn std::error::Error>> {
    let schema = Arc::new(RecordSchema::new(vec![
        FieldSchema::new("id", FieldType::Int).with_key(KeyRole::Id),
        FieldSchema::new("src", FieldType::UInt).with_key(KeyRole::Source),
    ])?);
    let columns = vec![
        Column::Int {
            validity: None,
            values: Buffer::from_slice(&[42i64]),
        },
        Column::UInt {
            validity: None,
            values: Buffer::from_slice(&[0u64]),
        },
    ];
    let batch = RecordBatch::new(schema, columns, None, None, vec![])?;
    let value = Value::from_record_view(Arc::new(batch));
    assert_eq!(value.try_into_json_value()?, serde_json::json!(42));
    Ok(())
}

/// "… and an array of row objects otherwise."
#[test]
fn multi_row_view_reads_as_a_json_array_of_row_objects() -> Result<(), Box<dyn std::error::Error>> {
    let value = Value::from_record_view(Arc::new(two_row_batch()?));
    assert_eq!(
        value.try_into_json_value()?,
        serde_json::json!([{"value": 1}, {"value": 2}])
    );
    Ok(())
}

/// A `Null` cell reads as the base `None`, so the `_option` conversions answer `None` — through
/// `Value` (`CombinedValue`), which is what a command's argument binds through, not only through
/// `ExtValue` directly.
#[test]
fn null_cell_reads_as_none_through_the_option_hooks() -> Result<(), Box<dyn std::error::Error>> {
    let null = Value::from_record_view(Arc::new(one_null_int_cell_batch()?));
    assert_eq!(null.try_into_i64_option()?, None);
    assert_eq!(null.try_into_f64_option()?, None);

    let present = Value::from_record_view(Arc::new(one_row_one_column_batch()?));
    assert_eq!(present.try_into_i64_option()?, Some(42));
    assert_eq!(present.try_into_f64_option()?, Some(42.0));
    Ok(())
}

/// A one-row view with a single (nullable) `Text` field holding `cell`.
fn one_text_cell_view(cell: FieldValue) -> Result<Value, Box<dyn std::error::Error>> {
    use liquers_records::{RecordBatchMut, RecordViewMut};
    let schema = Arc::new(RecordSchema::new(vec![FieldSchema::new(
        "t",
        FieldType::Text,
    )])?);
    let mut batch = RecordBatchMut::new(schema);
    batch.append_row(&[cell])?;
    Ok(Value::from_record_view(Arc::new(batch.freeze()?)))
}

/// A `Null` cell is `None` through `try_into_string_option` too, not the text `"None"`
/// (`NULL-CELL-READS-AS-THE-TEXT-NONE`).
#[test]
fn null_text_cell_string_option_is_none() -> Result<(), Box<dyn std::error::Error>> {
    let null = one_text_cell_view(FieldValue::Null)?;
    assert_eq!(null.try_into_string_option()?, None);

    let null_int = Value::from_record_view(Arc::new(one_null_int_cell_batch()?));
    assert_eq!(null_int.try_into_string_option()?, None);
    Ok(())
}

#[test]
fn text_cell_string_option_is_some() -> Result<(), Box<dyn std::error::Error>> {
    let text = one_text_cell_view(FieldValue::Text(Arc::from("x")))?;
    assert_eq!(text.try_into_string_option()?, Some("x".to_string()));

    // A non-text cell reads as its own string conversion, wrapped in `Some`.
    let int = Value::from_record_view(Arc::new(one_row_one_column_batch()?));
    assert_eq!(int.try_into_string_option()?, Some(int.try_into_string()?));
    Ok(())
}

fn sum_prices(prices: Vec<f64>) -> Result<Value, Error> {
    Ok(Value::from(prices.iter().sum::<f64>()))
}

/// A link inside a `multiple` parameter is materialized as JSON (`materialize_link_json`), so a
/// one-cell view bound there needs `try_into_json_value` to give the scalar.
#[tokio::test]
async fn record_cell_binds_inside_a_multiple_parameter_through_a_link(
) -> Result<(), Box<dyn std::error::Error>> {
    let envref = {
        let mut env = DefaultEnvironment::<Value>::new();
        {
            let cr = env.get_mut_command_registry();
            register_command!(cr, fn price_view() -> result)?;
            register_command!(cr, fn sum_prices(prices: Vec<f64> multiple) -> result)?;
        }
        env.with_async_store(Box::new(AsyncMemoryStore::new(&Key::new())));
        env.to_ref()
    };

    let asset = envref
        .evaluate("sum_prices-~X~price_view~E-~X~price_view~E")
        .await?;
    let state = asset.get().await?;
    assert_eq!(state.value()?.try_into_f64()?, 7.0);
    Ok(())
}
