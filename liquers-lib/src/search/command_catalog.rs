//! `ns-search/commands`: the command registry as records.

use std::sync::Arc;

use liquers_core::command_metadata::{
    ArgumentInfo, CommandKey, CommandMetadata, CommandParameterValue, VariadicShape,
};
use liquers_core::context::{Context, Environment};
use liquers_core::error::Error;

use crate::records::{
    FieldRole, FieldSchema, FieldType, FieldValue, KeyRole, RecordBatchMut, RecordSchema,
    RecordView, RecordViewMut,
};
use crate::value::{ExtValueInterface, Value};

/// The query fragment that calls a command: `ns-<namespace>/<name>`, or the bare name for the
/// empty or `root` namespace. The realm is not shown (decision D5).
pub fn command_query(command: &CommandMetadata) -> String {
    match command.namespace.as_str() {
        "" | "root" => command.name.clone(),
        namespace => format!("ns-{namespace}/{}", command.name),
    }
}

use crate::utils::argument_type_name as type_name;

fn default_text(default: &CommandParameterValue) -> Option<String> {
    match default {
        CommandParameterValue::Value(value) => {
            Some(serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}")))
        }
        CommandParameterValue::Query(query) => Some(format!("query \"{}\"", query.encode())),
        CommandParameterValue::Pipeline(pipeline) => {
            Some(format!("pipeline {}", pipeline.to_json()))
        }
        CommandParameterValue::None => None,
    }
}

fn argument_text(argument: &ArgumentInfo) -> String {
    let mut out = format!("{}: {}", argument.name, type_name(&argument.argument_type));
    if argument.multiple {
        // The shape says how the remaining parameters group: pairs, a dictionary, a JSON value.
        out = match &argument.shape {
            VariadicShape::List => format!("{out}..."),
            VariadicShape::Tuples(components) => format!(
                "{}: ({})...",
                argument.name,
                components
                    .iter()
                    .map(type_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            VariadicShape::Map => format!(
                "{}: {{String: {}}}...",
                argument.name,
                type_name(&argument.argument_type)
            ),
            VariadicShape::Json => format!("{}: JSON...", argument.name),
        };
    } else if let Some(default) = default_text(&argument.default) {
        out.push_str(" = ");
        out.push_str(&default);
    }
    out
}

/// The command's signature as a call: `ns-search/search(query: String = "", rank: Boolean = …)`.
pub fn signature(command: &CommandMetadata) -> String {
    let arguments: Vec<String> = command
        .arguments
        .iter()
        .filter(|argument| !argument.injected)
        .map(argument_text)
        .collect();
    format!("{}({})", command_query(command), arguments.join(", "))
}

fn schema() -> Result<Arc<RecordSchema>, Error> {
    let name_role = || FieldRole::text().and_stored();
    Ok(Arc::new(RecordSchema::new(vec![
        FieldSchema::new("id", FieldType::Text).with_key(KeyRole::Id),
        FieldSchema::new("query", FieldType::Text).with_role(FieldRole::keyword()),
        FieldSchema::new("realm", FieldType::Text).with_role(name_role()),
        FieldSchema::new("namespace", FieldType::Text).with_role(name_role()),
        FieldSchema::new("name", FieldType::Text).with_role(name_role()),
        FieldSchema::new("module", FieldType::Text).with_role(name_role()),
        FieldSchema::new("title", FieldType::Text).with_role(FieldRole::text().and_stored()),
        FieldSchema::new("description", FieldType::Text).with_role(FieldRole::text().and_stored()),
        FieldSchema::new("doc", FieldType::Text).with_role(FieldRole::text().and_stored()),
        FieldSchema::new("volatile", FieldType::Bool).with_role(FieldRole::keyword()),
        FieldSchema::new("output_filename", FieldType::Text).with_role(FieldRole::keyword()),
    ])?))
}

fn text(value: &str) -> FieldValue {
    if value.is_empty() {
        FieldValue::Null
    } else {
        FieldValue::Text(Arc::from(value))
    }
}

/// `ns-search/commands`. `namespace` selects one namespace (`rec` or `ns-rec`); empty means all.
pub async fn commands<E: Environment<Value = Value>>(
    namespace: String,
    context: Context<E>,
) -> Result<Value, Error> {
    let wanted = namespace
        .strip_prefix("ns-")
        .unwrap_or(&namespace)
        .to_string();
    let envref = context.get_envref();
    let registry = envref.get_command_metadata_registry();
    // Declared-only realms (`store_config`) are configuration, not commands a query can run.
    let mut selected: Vec<&CommandMetadata> = registry
        .executable_commands()
        .filter(|command| wanted.is_empty() || command.namespace == wanted)
        .collect();
    selected
        .sort_by(|a, b| (&a.namespace, &a.name, &a.realm).cmp(&(&b.namespace, &b.name, &b.realm)));
    let mut batch = RecordBatchMut::with_capacity(schema()?, selected.len());
    for command in selected {
        batch.append_row(&[
            FieldValue::Text(Arc::from(CommandKey::from(command).to_string().as_str())),
            FieldValue::Text(Arc::from(command_query(command).as_str())),
            text(&command.realm),
            text(&command.namespace),
            text(&command.name),
            text(&command.module),
            text(&command.label),
            FieldValue::Text(Arc::from(signature(command).as_str())),
            text(&command.doc),
            FieldValue::Bool(command.volatile),
            text(&command.filename),
        ])?;
    }
    let view: Arc<dyn RecordView> = Arc::new(batch.freeze()?);
    Ok(Value::from_record_view(view))
}
