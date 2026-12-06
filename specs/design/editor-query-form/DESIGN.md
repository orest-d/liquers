---
id: EDITOR-QUERY-FORM
kind: design
title: Let the query editor and the recipes editor store a query as a pipeline, always or once it is long
form: compact
workflow: liquers-project
status: in_review
phase: high-level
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
