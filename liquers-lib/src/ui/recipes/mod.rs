//! Recipe editors: a narrow side panel over a folder's `recipes.yaml` (an outline of its recipes,
//! or the tree of their dependencies), a form for one recipe, and a YAML window with highlighting
//! (design `recipes-editor`).
//!
//! The recipe list is not a value type. The panel reads and writes `recipes.yaml` as document
//! text through a value accessor, keeps a working copy as a
//! [`TreeEditor`](liquers_core::recipe_tree::TreeEditor) (so a rename rewrites the references to
//! the node, a used name is made unique, and an edit that would add a cycle is refused), and opens
//! one [`RecipeForm`] per recipe, keyed by filename. New adds an empty `<n>.node` node; a file with
//! a `tree:` section that fails its check is edited as plain recipes under a notice
//! ([`RecipesState::tree_notice`]), and edits a failed write left in memory are marked
//! ([`RecipesState::unsaved`]). A single recipe is edited through the `acc/recipe_file` accessor,
//! which finds the recipe by its filename, not by its position.
//!
//! A host can name an [`OpenCommand`] (`lui/recipes_editor-<namespace>-<command>`, or
//! [`RecipesElement::with_open_command`]): a row click then runs it on the clicked node's key
//! instead of opening the recipe form, and the row menu's Edit still opens the form (design
//! `recipes-editor-open-action`).
//!
//! Both elements take a [`StoredForm`](crate::ui::editor::StoredForm)
//! (`lui/recipes_editor-<namespace>-<command>-<query_form>-<max_query_length>`, the panel's
//! settings, or `with_stored_form`): the recipe forms then write a recipe as a pipeline, always or
//! once its query is longer than the limit (design `editor-query-form`). A recipe with argument
//! overrides keeps a query ([`RecipeForm::form_note`]); one with both a pipeline and a query is
//! edited as one pipeline.
//!
//! # Main components
//!
//! - [`RecipesElement`]: the panel, built by `ns-lui/recipes_editor`; [`OpenCommand`]: what a row
//!   click runs instead of the form. The panel's model is a
//!   [`RecipesState`], changed by [`RecipesCommand`]s, which return the [`RecipesEffect`] the
//!   element performs (an accessor write, a tree save with stored-file renames, a query).
//! - [`RecipeElement`]: one recipe as a form (`ns-lui/recipe_editor`).
//! - [`RecipeForm`], [`FormCommand`], [`FormChange`]: the form, with the query editor inside.
//! - [`RecipeRow`], [`RowSource`], [`RowStatus`], [`menu_items`]: the panel's rows, their status
//!   (a coloured circle, or a percentage while in progress), their tooltips and context menus.
//! - [`yaml_spans`], [`parse_recipes`]: the YAML window's highlighting and parse errors.
//!
//! # Where it is used
//!
//! - `crate::egui::recipes` (feature `egui`) draws the panel, the form windows and the YAML window.
//! - `crate::ui::web::recipes` (feature `webui`) renders them as HTML.
//! - `crate::ui::commands`: `lui/recipes_editor` and `lui/recipe_editor` build the elements.
//!
//! # Related concepts
//!
//! - `specs/reference/RECIPE_TREES.md`: nodes, references and the checks a tree edit passes.
//! - `specs/reference/VALUE_ACCESSORS.md`: how the panel reads and writes the file.
//! - `specs/reference/UI_INTERFACE_FSD.md`: elements, messages and the runner.
//!
//! # Examples
//!
//! ```
//! use liquers_lib::ui::recipes::{RecipesCommand, RecipesEffect, RecipesState};
//! use liquers_lib::value::Value;
//!
//! let mut state = RecipesState::new(Default::default()).with_folder(Some("data".into()));
//! state.on_snapshot(&Value::from("recipes:\n- {query: b.csv, title: B}\n"), None).unwrap();
//! assert_eq!(state.rows()[0].name, "b.csv");
//! // The working copy changes at once; the write is what the effect asks for.
//! let effect = state.apply(RecipesCommand::Rename { from: "b.csv".into(), to: "c".into() }).unwrap();
//! assert!(matches!(effect, RecipesEffect::None | RecipesEffect::Write { .. } | RecipesEffect::SaveTree { .. }));
//! ```
//!
//! Writing recipes as pipelines:
//!
//! ```
//! use liquers_lib::ui::editor::{EditorCommand, StoredForm};
//! use liquers_lib::ui::recipes::{FormCommand, RecipesCommand, RecipesState};
//! use liquers_lib::value::Value;
//!
//! let mut state = RecipesState::new(Default::default()).with_stored_form(StoredForm::Pipeline);
//! state.on_snapshot(&Value::from("recipes:\n- {query: -R/data/b.csv/-/b.csv}\n"), None).unwrap();
//! state.apply(RecipesCommand::Open("b.csv".into())).unwrap();
//! let edit = FormCommand::Editor(EditorCommand::SetText("-R/data/c.csv/-/b.csv".into()));
//! state.apply(RecipesCommand::Form { id: "b.csv".into(), command: edit }).unwrap();
//! let recipe = state.list().unwrap().get("b.csv").unwrap().clone();
//! assert!(recipe.query.is_empty());
//! assert_eq!(recipe.pipeline.unwrap().filename.as_deref(), Some("b.csv"));
//! ```

mod element;
mod form;
mod rows;
mod state;
#[cfg(test)]
mod tests;
mod yaml;

pub use element::{
    form_field_changes, panel_commands, recipes_folder, NewDialog, RecipeElement, RecipesElement,
    RecipesUi,
};
pub use form::{FormChange, FormCommand, RecipeForm};
pub use rows::{
    findings_by_row, menu_items, status_label, MenuAction, MenuItem, RecipeLabel, RecipeRow,
    RecipesView, RowSource, RowStatus,
};
pub use state::{OpenCommand, RecipesCommand, RecipesEffect, RecipesState, YamlBuffer};
pub use yaml::{parse_recipes, yaml_spans};
