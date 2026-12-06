---
id: EDITOR-QUERY-FORM
kind: design
title: Let the query editor and the recipes editor store a query as a pipeline, always or once it is long
form: compact
workflow: liquers-project
status: complete
area: [lib/ui, lib/egui]
issues: [QUERY-EDITOR-CANNOT-STORE-A-LONG-QUERY-AS-A-PIPELINE]
affects_docs: [reference/UI_INTERFACE_FSD.md, reference/PIPELINES.md]
created: 2026-12-06
---
# Let the query editor and the recipes editor store a query as a pipeline, always or once it is long

The query and pipeline editor writes back the form it loaded: a query stays a query, a pipeline
stays a pipeline. This design gives it a **stored form** setting: *keep* (today), *pipeline*
(always) or *auto* (a pipeline once the query text is longer than a limit). The recipes editor
passes its setting to every recipe form it opens, so `recipes.yaml` gets readable pipelines
instead of ever longer query lines.

- **2026-12-06** Phase 1 from Orest's request: "an option for a tree recipes editor to stick to a
  pipeline version - or to automatically switch to a pipeline when the query gets too long. I
  believe this option should be present already in the PipelineEditor."
  Checked: it is not. `EditorMode` (Simple / Advanced) and `Density` only change the drawing;
  the stored form is fixed by `EditorState::load` (`liquers-lib/src/ui/editor/state.rs`), which
  makes an `Edited::Query` of anything that reads as a query. `QueryEditor` even refuses an edit
  after which the pipeline has no query form. `RecipeForm` (`ui/recipes/form.rs`) writes
  `recipe.query` or `recipe.pipeline` by the same rule.

- **2026-12-06 17:10** Orest asked whether the editor command has an option to pick the form
  (yes: AC-8, `query_form` / `max_query_length`), then said `proceed all`. Pre-approved after
  Phase 1 on 2026-12-06; open questions take the recommended answers (Design Readiness).

## Phase 1: High-Level Design

### Purpose

One setting, owned by the editor (`ui/editor/`), decides whether an edit is written as a query or
as a pipeline. The recipes editor and the single-recipe editor reuse it rather than deciding
themselves. Nothing changes for an editor or a recipes editor that does not set it.

### Problem Example

`recipes.yaml` in the recipes editor holds

```yaml
recipes:
- query: -R/data/sales.csv/-/ns-pl/from_csv/is_in-region-EU-US/sort-amount-f/head-10/eu.csv
```

(83 characters, checked with `liquers-validate`). The user adds `select-region-amount` in the
recipe form.
**Today** the line grows to 104 characters, and every further step lengthens it.
**Wanted**, with the recipes editor set to *auto* with a limit of 80 (or to *pipeline*): the
recipe is written as

```yaml
recipes:
- pipeline:
    elements:
    - resource: data/sales.csv
    - {action: from_csv, ns: pl}
    - {action: is_in, ns: pl, parameters: [region, EU, US]}
    - {action: sort, ns: pl, parameters: [amount, f]}
    - {action: head, ns: pl, parameters: [10]}
    - {action: select, ns: pl, parameters: [region, amount]}
    filename: eu.csv
```

(`Pipeline`'s serialization, `PIPELINES.md` §1, without source positions and with `10` typed as
the argument's integer; see AC-11). The query text above the step cards still shows the query
form, and the recipe evaluates the same.

Checked: `serde_yaml` of `Pipeline::try_from(&query)` today writes a `pos:` map (line, column,
offset) on every element and every parameter, and `head`'s `10` as the string `'10'`, which more
than triples the YAML.

### Scope and Acceptance Criteria

- **AC-1** Long query written as a pipeline (the problem example)
  WHEN a query editor or a recipe form set to *auto* with limit `n` applies an edit whose result
  has a query form longer than `n` characters
  THEN the result is written as a pipeline (a recipe: `pipeline:` set, `query:` empty).
- **AC-2** Always a pipeline
  WHEN the setting is *pipeline* and any edit is applied
  THEN the result is written as a pipeline, whatever its length.
- **AC-3** Keep is today's behaviour and the default
  WHEN the setting is not given (an editor or a saved UI from before this change)
  THEN a query is written as a query and a pipeline as a pipeline, exactly as today.
- **AC-4** Short again
  WHEN the setting is *auto* and an edit makes a pipeline that has a query form of at most `n`
  characters
  THEN it is written as a query (see open question 3).
- **AC-5** No query form
  WHEN the setting is *auto* or *pipeline* and an edit leaves no query form (a null argument, an
  object value; `PIPELINES.md` rules P1, S4)
  THEN the edit is applied and written as a pipeline, where *keep* on a query refuses it as today.
- **AC-6** Opening rewrites nothing
  WHEN a recipe or value is opened under *auto* or *pipeline*
  THEN nothing is written until the first edit; the stored form changes only with a write.
- **AC-7** The recipes editor passes its setting on
  WHEN a recipes editor has a stored-form setting
  THEN every recipe form it opens uses it, and changing it applies to forms already open.
- **AC-8** Set from a query, from Rust and from the panel
  WHEN `lui/recipes_editor` or `lui/query_editor` is evaluated with the stored-form arguments, the
  Rust setter is called, or the user picks the setting in the panel's menu (egui and browser)
  THEN the element uses it; an unknown form or a limit below 1 fails the command.
- **AC-9** Saved with the element
  WHEN an element with a setting is serialized and loaded again
  THEN it keeps it; an element saved before this change loads as *keep*.
- **AC-10** A recipe with both a pipeline and a query loses nothing
  WHEN a recipe has `pipeline:` and `query:` and is edited in the recipe form
  THEN neither part is dropped (today the form opens only the query and clears `pipeline:` on the
  first write; see open question 5).
- **AC-11** A written pipeline is clean
  WHEN a query is written as a pipeline
  THEN the pipeline carries no source positions, and each scalar parameter has the type of its
  command argument where the registry gives one (`head: [10]`, not `['10']`); reading it back and
  converting it to a query gives the same query.

Out of scope: editing inside a nested pipeline (`EDITOR-CANNOT-EDIT-INSIDE-A-NESTED-PIPELINE`);
how the tree editor's rename writes recipes (`TreeEditor` keeps each recipe's form); a stored
form for the action, resource and key editors (they have one form).

### Language Integration

Not a new feature in the guide's sense: an option of the Rust UI editors.
`LANGUAGE-INTEGRATION_GUIDE.md` unchanged. Python (`liquers-py`) and JavaScript (`liquers-web`):
**not needed**, neither binds these UI elements (their own pipeline editors return either form on
request already).

### Documentation Intent

- Reference: `reference/UI_INTERFACE_FSD.md` §Editors (the setting) and §Recipe editors (passed
  on, AC-10); `reference/PIPELINES.md` §8 (one sentence pointing to it).
- API docs: `liquers-lib/src/ui/editor/mod.rs` and `liquers-lib/src/ui/recipes/mod.rs` module docs
  (the setting, with an executed example).
- User guides: none; the editors are not in the user guides (`USER-GUIDES-DO-NOT-DESCRIBE-THE-EDITORS`).
- Designs: a scope note in `recipes-editor` pointing here.

### Open Questions

1. **What "too long" measures.** Recommended: characters of the encoded query (what the user sees
   in `recipes.yaml`), default limit **80**. Alternative: the number of actions.
2. **Where the setting lives.** Recommended: on the element (saved with the UI, like `mode` and
   `density`), set by arguments, Rust and a panel menu. Alternative or addition: a `query_form:`
   entry in the `tree:` section of `recipes.yaml`, so the file carries its own convention to
   every editor that opens it.
3. **Does *auto* switch back to a query (AC-4)?** Recommended: yes, so the form follows the
   content and is the same whoever edits it. Alternative: never go back; a recipe once a pipeline
   stays one, so a hand-written short pipeline is never turned into a query.
4. **A *query* setting** (always a query when there is a query form, turning pipelines back)?
   Recommended: not now; *auto* with a large limit comes close.
5. **A recipe with both parts (AC-10).** Recommended: the form edits the combined pipeline
   (`Recipe::combined_pipeline`) and writes it as one `pipeline:` under *pipeline* / *auto*, or
   back as the two parts under *keep* when the edit left the pipeline part untouched; when the
   recipe has argument or link overrides (which need a query), the form opens read-only with a
   note. Alternative: always read-only with a note, and full editing later.
6. **Arguments of the commands.** Recommended: `query_form: String = "keep"` (`keep`, `pipeline`,
   `auto`) and `max_query_length: i64 = 80`, added after the existing ones, so
   `…/ns-lui/recipes_editor---auto-60` sets *auto* at 60 on a panel with no open command.
7. **Typing scalars when converting (AC-11).** Recommended: yes, with the registry the editor
   already holds, so the YAML reads as written by hand. Alternative: strip positions only and keep
   parameters as text (`'10'`), which is how `Pipeline::try_from(&query)` leaves them.

### Design Readiness

Pre-approved by `proceed all`; the open questions take the recommended answers: (1) characters
of the encoded query, limit 80; (2) on the element; (3) *auto* goes back to a query; (4) no
*query* setting; (6) the two arguments; (7) scalars typed. Assumptions made while writing Phase 2,
none needing a decision:

- **(5) narrowed.** A recipe with both parts is edited as its combined pipeline and written as one
  `pipeline:` (or as a query under *auto* when short), under every setting; splitting it back into
  two parts is not attempted. With argument or link overrides it opens read-only with a note.
- **Overrides keep a query.** A recipe with argument or link overrides is written as a query
  whatever the setting, since overrides need a query to apply to (`Recipe::combined_pipeline`
  refuses them on a pipeline alone); the form's note says so.
- **Menu.** The recipes editor's settings (egui) and toolbar (browser) offer the form; the limit
  is an egui number field and an argument, not a browser control. The standalone query editor
  takes the setting from its arguments and Rust only.

## Phase 2: Architecture

### Solution

The setting is a `StoredForm` on `EditorState` (`liquers-lib/src/ui/editor/`). Under *pipeline* or
*auto* a query editor holds its working copy as a `PipelineEditor`, so no edit is refused for
lacking a query form (AC-5); the form is decided only when a value leaves the editor (write and
preview), from the copy: *pipeline* gives the clean pipeline, *auto* gives the query when the
pipeline converts to one of at most `max_length` characters, else the clean pipeline. *Keep*
behaves as today. "Clean" is `Pipeline::typed_with(&registry)` followed by a new core
`Pipeline::without_positions()` (AC-11). Only the `Query` kind is affected; the action, resource
and key editors have one form.

`RecipeForm` holds a `StoredForm` and gives its editor the *effective* one (*keep* when the recipe
has overrides). It loads a recipe with both parts as `combined_pipeline()`, and writes a pipeline
result into `recipe.pipeline` with `recipe.query` empty, carrying the node's filename into the
pipeline as it does for a query. `RecipesState` keeps the panel's setting and passes it to every
form; `RecipesElement`, `RecipeElement` and `EditorElement` serialize it (`#[serde(default)]`).

Rejected: deciding the form in `RecipeForm` only (the query editor could not use it, and edits
without a query form would still be refused); converting on load (AC-6); a setting in
`recipes.yaml` (open question 2).

**Known-issue preflight.** `EDITOR-CANNOT-EDIT-INSIDE-A-NESTED-PIPELINE`: unaffected, the setting
works at the top level. `RECIPE-OVERRIDES-MISS-A-FINAL-PIPELINE-COMMAND`: the reason overrides
keep a query; not blocking. Namespace: `lui` only.

### Changes

- `liquers-core/src/pipeline/mod.rs`: `impl Pipeline { pub fn without_positions(&self) -> Pipeline }`
  — every `pos` cleared, nested pipelines included.
- `liquers-lib/src/ui/editor/form.rs` (new): `pub enum StoredForm { #[default] Keep, Pipeline,
  Auto { max_length: usize } }` (serde snake_case), `StoredForm::parse(form: &str, max_length: i64)
  -> Result<StoredForm, Error>`, `as_str()`, `DEFAULT_MAX_QUERY_LENGTH = 80`; re-exported from
  `ui::editor`.
- `ui/editor/state.rs`: `EditorState::{with_stored_form, set_stored_form, stored_form}`; `load`
  opens a query as `Edited::Pipeline` under *pipeline* / *auto*; a private `output(&Edited) ->
  Value` replaces `Edited::value` in `write`, `commit`, `on_written` and `value()`. Switching to
  *keep* turns a copy that was loaded as a query back into a `QueryEditor` when it has a query form.
- `ui/editor/element.rs`: `EditorElement` field `stored_form`, `with_stored_form` /
  `set_stored_form`, passed to the state it builds.
- `ui/recipes/form.rs`: `RecipeForm::{set_stored_form, stored_form}`; `query_value` loads
  combined recipes; read-only note for both parts with overrides; pipeline write path.
- `ui/recipes/state.rs`: `RecipesCommand::SetStoredForm(StoredForm)`, `with_stored_form`,
  `stored_form()`. `ui/recipes/element.rs`: field and builder on `RecipesElement` and
  `RecipeElement`; `panel_commands` reads `change:query_form`.
- `egui/recipes.rs` settings group, `ui/web/recipes.rs` toolbar `<select data-lq-field="query_form">`.
- `ui/commands.rs`: `query_editor`, `recipes_editor`, `recipe_editor` gain `query_form: String =
  "keep"` (enum `keep`/`pipeline`/`auto`) and `max_query_length: i64 = 80`, after the existing
  arguments; `specs/command_registry.yaml` regenerated.
- Errors: `Error::general_error` for an unknown form or a limit below 1. All sync.
- Docs: `UI_INTERFACE_FSD.md` §Editors and §Recipe editors, `PIPELINES.md` §8; module docs of
  `ui/editor/mod.rs` and `ui/recipes/mod.rs`.

### Risks

Saved UIs load as *keep* (serde default), so nothing changes unasked. The positional argument
order of the three commands only grows at the end. Existing editor tests keep *keep*. Certainty
high: the conversion functions exist and are tested in core.

## Phase 3: Examples and Tests

### Examples

The problem example is the primary one (AC-1): the recipes editor built with
`…/ns-lui/recipes_editor---auto-80`, `select-region-amount` added in the form, `recipes.yaml`
gets the clean pipeline. Secondary: `lui/query_editor-preview-pipeline` over a query accessor
writes a pipeline value on the first edit.

### Tests

`liquers-core/src/pipeline/tests.rs`:
- `without_positions_clears_every_position` (AC-11)

`liquers-lib/src/ui/editor/tests.rs`:
- `stored_form_keep_writes_the_loaded_form` (AC-3)
- `stored_form_pipeline_writes_a_clean_pipeline` (AC-2, AC-11)
- `stored_form_auto_switches_past_the_limit_and_back` (AC-1, AC-4)
- `stored_form_allows_an_edit_without_a_query_form` (AC-5)
- `stored_form_opening_writes_nothing` (AC-6)
- `stored_form_parses_its_arguments` (AC-8)
- `editor_element_keeps_its_stored_form` (AC-9)

`liquers-lib/src/ui/recipes/tests.rs`:
- `form_writes_a_long_query_as_a_pipeline_with_its_filename` (AC-1)
- `form_with_overrides_keeps_a_query` (AC-1)
- `form_edits_a_recipe_with_both_parts` (AC-10)
- `form_with_both_parts_and_overrides_is_read_only` (AC-10)
- `panel_passes_its_stored_form_to_open_forms` (AC-7)
- `web_select_sets_the_stored_form` (AC-8)
- `recipes_element_keeps_its_stored_form` (AC-9)

`liquers-lib/tests/ui_recipes_editor.rs`:
- `recipes_editor_command_takes_a_stored_form` (AC-8)

Run: `cargo test -p liquers-lib --lib ui:: && cargo test -p liquers-lib --test ui_recipes_editor`,
`cargo test -p liquers-core --lib pipeline`.

## Phase 4: Implementation Plan

### Steps

- [x] 1. `liquers-core/src/pipeline/mod.rs` `Pipeline::without_positions` + test — `cargo test -p liquers-core --lib pipeline` (b3614ae)
- [x] 2. `ui/editor/form.rs` `StoredForm`; `EditorState` load/output/setters; `EditorElement` field + tests — `cargo test -p liquers-lib --lib ui::editor` (b3614ae)
- [x] 3. `ui/recipes/form.rs`, `state.rs`, `element.rs` (both elements, web events) + tests — `cargo test -p liquers-lib --lib ui::recipes` (f23a191)
- [x] 4. egui settings and browser select (`egui/recipes.rs`, `ui/web/recipes.rs`) — `cargo test -p liquers-lib --lib` (f23a191)
- [x] 5. `ui/commands.rs` arguments, `specs/command_registry.yaml` regenerated, integration test — `cargo test -p liquers-lib --test ui_recipes_editor --test registry_export` (b31b8f1)
- [x] 6. Docs: `UI_INTERFACE_FSD.md`, `PIPELINES.md`, module docs — `python3 scripts/check_api_docs.py …`, `python3 scripts/docs_index.py --check` (this commit)

### Validation

`cargo test -p liquers-lib --lib --tests`; `bash scripts/check-build-matrix.sh` (a new `ui`
module under `#[cfg]` features); `python3 scripts/check_api_docs.py` on the touched module files.

## Phase 5: Documentation

### Built versus approved

Built as approved in Phases 1-4, with the Design Readiness assumptions. AC-1 to AC-11 are covered
by the tests of Phase 3, all passing (`cargo test -p liquers-lib --lib --tests`, 636 unit tests;
`cargo test -p liquers-core --lib pipeline`). Differences:

- AC-5: no editor command on a query produces a value without a query form today, so the test
  shows the other half: under *auto* a pipeline without a query form is edited and written as a
  pipeline, and a query opened under *auto* is held as a pipeline editor.
- `lui/query_editor` takes the setting from its arguments and Rust only; the panel menus are the
  recipes editor's (as Design Readiness said).
- The recipe form shows `RecipeForm::form_note` when overrides keep a query (egui: under "Query";
  browser: `small.lq-recipe-note`).

- Review (Codex, PR #294): adding an override to a recipe written as a pipeline left an invalid
  recipe; `SetOverride` now turns it back into its query, or refuses when it has none
  (`override_turns_a_pipeline_recipe_back_into_a_query`). A query editor bound to a recipe's
  `/query` accessor could not write a pipeline; `QueryFieldStep` now reads and writes a
  pipeline-only recipe's pipeline (`query_field_takes_a_pipeline_and_a_query_again`,
  `VALUE_ACCESSORS.md` §6).

### Documents and module docs

- `reference/UI_INTERFACE_FSD.md` §Editors and §Recipe editors (stored form), History row, reviewed.
- `reference/PIPELINES.md` §8 (`without_positions`), History row, reviewed.
- Module docs: `liquers-lib/src/ui/editor/mod.rs`, `liquers-lib/src/ui/recipes/mod.rs` (an executed
  example each); `check_api_docs.py`: 0 warnings, 0 errors. `liquers-lib/src/ui/editor/form.rs` is
  a private module re-exported through `ui::editor`.
- `specs/command_registry.yaml` regenerated, CHANGELOG line added.
- Scope note in `design/recipes-editor/DESIGN.md`.
- User guides: none (the editors are not in them, `USER-GUIDES-DO-NOT-DESCRIBE-THE-EDITORS`).

### Issues

- `QUERY-EDITOR-CANNOT-STORE-A-LONG-QUERY-AS-A-PIPELINE`: closed.
- Found in passing, folded in (triage case 1): the recipe form dropped a recipe's pipeline part
  (AC-10); pipelines converted from queries serialized positions (AC-11).
- Found in passing, filed: `VALUE-DISPLAY-DOC-EXAMPLE-FAILS` (the value display's module example
  fails on `main`; not this design's area, needs a decision on which behaviour is right, so not
  eligible for an automatic fix).
- Language integration: not needed, as decided in Phase 1 (no binding of the UI editors).

### Learning

The form a value is written in is an editor concern, not a recipe one: deciding it where the value
leaves the editor (write and preview) kept the recipe form, the panel and the standalone editor on
one rule.

