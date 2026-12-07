//! Tests for the exported command registry and its committed copy.
//!
//! These need `#[tokio::test]`: `DefaultEnvironment::new()` builds a `DefaultAssetManager`,
//! which calls `tokio::spawn` and panics without a runtime.

// Only the freshness test reads the committed file.
#[cfg(all(
    feature = "egui",
    feature = "image-support",
    feature = "polars",
    feature = "records",
    feature = "templates",
    feature = "mem",
    feature = "markdown"
))]
use std::path::PathBuf;

use liquers_core::command_metadata::CommandMetadataRegistry;
use liquers_core::context::Environment;
use liquers_core::error::Error;
use liquers_core::validate::{
    validate_query, ValidationLevel, ValidationRegistryBuilder, ValidationStatus,
};
// Used by the freshness and variadic tests, both of which need the polars group.
#[cfg(feature = "polars")]
use liquers_core::command_metadata::CommandKey;
#[cfg(feature = "polars")]
use liquers_core::validate::from_json_or_yaml;
use liquers_lib::environment::{CommandRegistryAccess, DefaultEnvironment};
use liquers_lib::ui::payload::SimpleUIPayload;
use liquers_lib::value::Value;

// The `register_*_commands!` macros expand to code naming these unqualified.
#[allow(unused_imports)]
use liquers_core::{
    command_metadata::{ArgumentType, CommandDefinition, CommandParameterValue},
    context::{Context, Environment as _},
    state::State,
    value::ValueInterface,
};
#[allow(unused_imports)]
use liquers_lib::value::simple::SimpleValue;

type CommandEnvironment = DefaultEnvironment<Value, SimpleUIPayload>;

/// Build the registry the exporter would produce with every compiled-in group.
///
/// Mirrors the binary group by group, so the test builds exactly what the exporter builds.
/// `register_all_commands!` registers the same union of enabled groups and is checked on its own
/// in `tests/register_all_commands.rs`.
fn full_registry() -> Result<CommandMetadataRegistry, Error> {
    let mut env = CommandEnvironment::new();
    {
        let cr = env.get_mut_command_registry();
        liquers_lib::register_core_commands!(cr)?;
        liquers_lib::register_lui_commands!(cr)?;
        #[cfg(feature = "egui")]
        liquers_lib::register_egui_commands!(cr)?;
        #[cfg(feature = "image-support")]
        liquers_lib::register_image_commands!(cr)?;
        #[cfg(feature = "polars")]
        liquers_lib::register_polars_commands!(cr)?;
        #[cfg(feature = "records")]
        liquers_lib::register_records_commands!(cr)?;
        #[cfg(feature = "records")]
        liquers_lib::register_search_commands!(cr)?;
        #[cfg(feature = "templates")]
        liquers_lib::register_template_commands!(cr)?;
        #[cfg(feature = "mem")]
        liquers_lib::register_mem_commands!(cr)?;
        #[cfg(feature = "markdown")]
        liquers_lib::register_markdown_commands!(cr)?;
        liquers_lib::register_accessor_commands!(cr)?;
    }
    Ok(env.get_command_metadata_registry().clone())
}

#[cfg(all(
    feature = "egui",
    feature = "image-support",
    feature = "polars",
    feature = "records",
    feature = "templates",
    feature = "mem",
    feature = "markdown"
))]
fn committed_registry_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("specs/command_registry.yaml")
}

/// I6 — guards against a silently empty export.
///
/// The count floor is what `core` + `lui` alone register, because those are the only groups a
/// `--no-default-features` build compiles in. Each optional group is guarded by a command it must
/// contain instead: an anchor catches a group that silently exported nothing, and unlike a count
/// it does not have to be revised every time a command is added.
#[tokio::test]
async fn exported_registry_is_nonempty() -> Result<(), Error> {
    let registry = full_registry()?;
    assert!(
        registry.commands.len() >= 15,
        "suspiciously small export: {} commands",
        registry.commands.len()
    );
    assert!(registry.find_command("", "root", "to_text").is_some());

    #[cfg(feature = "egui")]
    assert!(
        registry.find_command("", "root", "text_editor").is_some(),
        "the egui group exported nothing"
    );
    #[cfg(feature = "image-support")]
    assert!(
        registry.find_command("", "img", "from_bytes").is_some(),
        "the image group exported nothing"
    );
    #[cfg(feature = "polars")]
    assert!(
        registry.find_command("", "pl", "head").is_some(),
        "the polars group exported nothing"
    );
    #[cfg(feature = "records")]
    assert!(
        registry.find_command("", "rec", "head").is_some(),
        "the records group exported nothing"
    );
    #[cfg(feature = "records")]
    assert!(
        registry.find_command("", "search", "catalog").is_some(),
        "the search group exported nothing"
    );
    #[cfg(feature = "templates")]
    assert!(
        registry.find_command("", "template", "render").is_some(),
        "the template group exported nothing"
    );
    #[cfg(feature = "markdown")]
    assert!(
        registry.find_command("", "md", "outline").is_some(),
        "the markdown group exported nothing"
    );
    Ok(())
}

/// I4 — the contract between the two binaries: what the exporter writes, the validator reads.
#[tokio::test]
async fn exported_registry_roundtrips_into_validator() -> Result<(), Error> {
    let registry = full_registry()?;
    let yaml = serde_yaml::to_string(&registry)
        .map_err(|e| Error::from_error(liquers_core::error::ErrorType::General, e))?;

    let mut builder = ValidationRegistryBuilder::new();
    builder.merge_str("exported.yaml", &yaml)?;
    let (validation_registry, provenance) = builder.build();

    assert_eq!(provenance.command_count, registry.commands.len());

    let result = validate_query(
        "-R/data/report.txt/-/to_text",
        0,
        ValidationLevel::Plan,
        &validation_registry,
    );
    assert_eq!(result.status, ValidationStatus::Ok, "{:?}", result.error);
    Ok(())
}

/// I5 — namespace filtering, as `--namespaces` performs it.
#[tokio::test]
async fn namespace_filtering_selects_expected_commands() -> Result<(), Error> {
    let mut registry = full_registry()?;
    let before = registry.commands.len();

    registry.commands.retain(|c| c.namespace == "pl");
    assert!(
        registry.commands.len() < before,
        "filtering must remove something"
    );

    #[cfg(feature = "polars")]
    {
        assert!(!registry.commands.is_empty(), "polars commands are in 'pl'");
        assert!(registry.find_command("", "pl", "head").is_some());
    }
    Ok(())
}

/// Compare two commands by signature, ignoring implementation identity.
///
/// `metadata_version` cannot be used for this: it is `#[serde(skip)]`, so it never reaches the
/// file and always reads back as zero. Instead this reproduces what
/// `CommandMetadataRegistry::calculate_metadata_version` hashes — the command with
/// `impl_version` zeroed — so an implementation edit does not fire the freshness test while any
/// signature, doc, label or argument change does.
///
/// Comparing structures rather than file bytes also keeps the test from failing spuriously on a
/// serde_yaml formatting change.
#[cfg(all(
    feature = "egui",
    feature = "image-support",
    feature = "polars",
    feature = "records",
    feature = "templates",
    feature = "mem",
    feature = "markdown"
))]
fn signature_of(command: &liquers_core::command_metadata::CommandMetadata) -> String {
    let mut command = command.clone();
    command.impl_version = liquers_core::metadata::Version::new(0);
    serde_json::to_string(&command).unwrap_or_else(|e| format!("unserializable: {e}"))
}

/// The committed registry must match the registered commands.
///
/// `specs/command_registry.yaml` is exported with the default features on, so only a build with
/// the same groups compiled in can compare against it. A reduced build registers a subset and
/// would report the missing groups as staleness.
#[cfg(all(
    feature = "egui",
    feature = "image-support",
    feature = "polars",
    feature = "records",
    feature = "templates",
    feature = "mem",
    feature = "markdown"
))]
#[tokio::test]
async fn committed_registry_is_fresh() -> Result<(), Error> {
    let path = committed_registry_path();
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::general_error(format!("Cannot read '{}': {}", path.display(), e)))?;
    let committed: CommandMetadataRegistry = from_json_or_yaml(&path.display().to_string(), &text)?;
    let current = full_registry()?;

    let regenerate = "Regenerate with:\n  cargo run -p liquers-lib --features cli \
                      --bin export-command-registry -- --format yaml -o specs/command_registry.yaml";

    // CommandKey is Eq + Hash but not Ord, so a hash set rather than a btree set.
    let committed_keys: std::collections::HashSet<CommandKey> =
        committed.commands.iter().map(|c| c.key()).collect();
    let current_keys: std::collections::HashSet<CommandKey> =
        current.commands.iter().map(|c| c.key()).collect();

    let mut missing: Vec<String> = current_keys
        .difference(&committed_keys)
        .map(|k| format!("{}/{}/{}", k.realm, k.namespace, k.name))
        .collect();
    let mut extra: Vec<String> = committed_keys
        .difference(&current_keys)
        .map(|k| format!("{}/{}/{}", k.realm, k.namespace, k.name))
        .collect();
    missing.sort();
    extra.sort();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "specs/command_registry.yaml is stale.\n  missing from the file: {missing:?}\n  \
         no longer registered: {extra:?}\n{regenerate}"
    );

    for command in &current.commands {
        let key = command.key();
        let committed_command = committed
            .get(key.clone())
            .expect("key sets already compared");
        assert_eq!(
            signature_of(committed_command),
            signature_of(command),
            "signature of '{}/{}/{}' changed since the last export.\n{regenerate}",
            key.realm,
            key.namespace,
            key.name
        );
    }
    Ok(())
}

/// The committed registry's implementation versions must match the code.
///
/// Separate from `committed_registry_is_fresh` (signatures) so the message says which kind of
/// change needs a regeneration: an edited command body changes `impl_version` only. With
/// `version: auto` that version hashes the whole function, so even a comment edit counts.
///
/// A `version: now` command takes the wall-clock time at registration, so it can never match a
/// committed file. `Version::kind` cannot recognise such a version reliably (the flag bit it reads
/// may also be clear in a hash), so it is detected by instability instead: two registrations in
/// the same process give it two different versions.
///
/// See specs/design/command-registry-impl-version-freshness/.
#[cfg(all(
    feature = "egui",
    feature = "image-support",
    feature = "polars",
    feature = "records",
    feature = "templates",
    feature = "mem",
    feature = "markdown"
))]
#[tokio::test]
async fn committed_registry_impl_versions_are_fresh() -> Result<(), Error> {
    let path = committed_registry_path();
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::general_error(format!("Cannot read '{}': {}", path.display(), e)))?;
    let committed: CommandMetadataRegistry = from_json_or_yaml(&path.display().to_string(), &text)?;
    let current = full_registry()?;
    let again = full_registry()?;

    let regenerate = "Regenerate with:\n  cargo run -p liquers-lib --features cli \
                      --bin export-command-registry -- --format yaml -o specs/command_registry.yaml";
    let name_of = |k: &CommandKey| format!("{}/{}/{}", k.realm, k.namespace, k.name);

    let mut time_based: Vec<String> = current
        .commands
        .iter()
        .filter(|c| {
            again
                .get(c.key())
                .is_some_and(|other| other.impl_version != c.impl_version)
        })
        .map(|c| name_of(&c.key()))
        .collect();
    time_based.sort();
    assert!(
        time_based.is_empty(),
        "{time_based:?} use `version: now`, which cannot be committed: their implementation \
         version changes every time they are registered. Use `version: auto` or a fixed version."
    );

    // Key sets are compared by `committed_registry_is_fresh`; a command missing on either side
    // is reported there, not here.
    let mut stale: Vec<String> = current
        .commands
        .iter()
        .filter_map(|c| {
            let committed_command = committed.get(c.key())?;
            (committed_command.impl_version != c.impl_version).then(|| {
                format!(
                    "{}: committed {}, current {}",
                    name_of(&c.key()),
                    committed_command.impl_version,
                    c.impl_version
                )
            })
        })
        .collect();
    stale.sort();
    assert!(
        stale.is_empty(),
        "specs/command_registry.yaml carries stale implementation versions (a command body \
         changed since the last export):\n  {}\n{regenerate}",
        stale.join("\n  ")
    );
    Ok(())
}

/// I6 — `multiple: true` together with an element-derived `argument_type` is a serde combination
/// that had never existed in an exported registry before variadic arguments became declarable
/// (`grep multiple specs/command_registry.yaml` returned nothing). Both fields are independently
/// skipped when at their default, so this confirms the *pairing* survives, not each field alone.
///
/// It also pins the element-type inference end to end: `Vec<String>` must export as
/// `argument_type: string`, not `any`. If it exported as `any`, `ParameterValue::from_string`
/// would hand every element to the command as a JSON string.
///
/// See specs/design/variadic-arguments-declaration/.
///
/// `pl/select_columns` comes from the polars group, so the test only exists where it is compiled
/// in — it is the only registered command declaring a variadic argument.
#[cfg(feature = "polars")]
#[tokio::test]
async fn variadic_argument_round_trips_through_the_registry() -> Result<(), Error> {
    let registry = full_registry()?;
    let key = CommandKey::new("", "pl", "select_columns");

    let before = registry
        .get(key.clone())
        .expect("pl/select_columns is registered");
    let before_argument = &before.arguments[0];
    assert!(
        before_argument.multiple,
        "pl/select_columns must declare a variadic argument"
    );
    assert_eq!(before_argument.argument_type, ArgumentType::String);

    let yaml = serde_yaml::to_string(&registry)
        .map_err(|e| Error::general_error(format!("could not serialize the registry: {e}")))?;
    let after: CommandMetadataRegistry = from_json_or_yaml("round-trip", &yaml)?;

    let after_argument = &after
        .get(key.clone())
        .expect("pl/select_columns survives the round trip")
        .arguments[0];
    assert!(
        after_argument.multiple,
        "`multiple` must survive the round trip"
    );
    assert_eq!(
        after_argument.argument_type,
        ArgumentType::String,
        "the element type must survive the round trip"
    );
    Ok(())
}

/// Phase 3 test 19 (AC-11) - `pl/head` is exported as an alias of `pl/slice`, and its definition,
/// head parameter and own argument survive the YAML round trip that the validator and the
/// committed `specs/command_registry.yaml` depend on. See specs/design/command-alias-contract/.
#[cfg(feature = "polars")]
#[tokio::test]
async fn pl_head_is_exported_as_alias_of_slice() -> Result<(), Error> {
    let registry = full_registry()?;
    let yaml = serde_yaml::to_string(&registry)
        .map_err(|e| Error::general_error(format!("could not serialize the registry: {e}")))?;
    let after: CommandMetadataRegistry = from_json_or_yaml("round-trip", &yaml)?;

    for registry in [&registry, &after] {
        let head = registry
            .get(CommandKey::new("", "pl", "head"))
            .expect("pl/head is registered");
        assert_eq!(
            head.definition,
            CommandDefinition::Alias {
                command: CommandKey::new("", "pl", "slice"),
                head_parameters: vec![CommandParameterValue::Value(0.into())],
            }
        );
        let names: Vec<&str> = head.arguments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["n"]);
        assert!(
            registry.alias_target(head)?.is_some(),
            "the exported alias validates against the exported registry"
        );
    }
    Ok(())
}
