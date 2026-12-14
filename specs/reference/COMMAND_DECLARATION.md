---
title: Command Declaration Format
kind: reference
audience: internal
area: [core/commands, web, py]
reviewed: 2026-12-14
---
# Command Declaration Format

## 1. What this describes

A **command declaration** is the author-facing way to say that a function is a command. It is the
runtime counterpart of the `register_command!` macro: where a Rust author writes a macro invocation
that the compiler expands, an author in a dynamic language writes a declaration that
`liquers-core` turns into [`CommandMetadata`](REGISTER_COMMAND_FSD.md) at run time.

This document is the shared basis for the language-specific guides. It defines what a declaration
means; how a Python decorator, a JavaScript object literal or a YAML document expresses it is each
guide's subject.

**Declaration and metadata are different things and the difference is the point:**

| | Declaration | `CommandMetadata` |
|---|---|---|
| Describes | how a function implements a command | the command itself |
| Audience | the command author | the planner, the UI, the registry |
| Nature | ergonomic, **partial**, additive | precise, authoritative, **complete** |
| Role | input | result |

A declaration is not a serialization of `CommandMetadata`. It is a *fragment* of one, composed with
other fragments and completed by rule.

## 2. Composition

The central concept. A declaration is **not read alone**: it is layered over what the host already
knows, because most of what a command needs is discoverable from the function itself.

```
1. populate   the host inspects the callable and builds a baseline    host-specific
2. enhance    the author's declaration is merged over the baseline    shared
3. apply      conventions reinterpret the composed result             shared
4. fill       defaults are derived for whatever is still absent       shared
5. build      convert to CommandMetadata, or report what is wrong     shared
```

**Introspection is the basis, not a fallback.** Python's `inspect.signature` yields parameter names,
type annotations and defaults exactly; JavaScript's source parse yields names only; a YAML document
has no introspection at all and starts from an empty baseline. Whatever a host can discover, it
should — and the author then supplies only what discovery cannot know: a label, a documentation
string, a namespace, a widget hint, an enum domain.

The consequence for an author is the property worth remembering: **you write only the difference.**
Adding a label to one argument does not require restating that argument's type or default.

Stages 2–5 behave identically in every language. Only stage 1 differs, which is why they are shared
code and stage 1 is not.

**Stage 1 should be as dumb as it can be.** Report the parameters the callable actually has, in
order, and let stage 3 recognise which of them are not command arguments at all. An integration that
decides for itself that a parameter named `context` is the execution context has re-implemented a
convention that every other language would then have to re-implement identically.

### 2.1 Merge rules

Merging is defined on the serialized form, so that *absent* and *present-but-default* are
distinguishable — a declaration that says nothing about `volatile` must not overwrite a discovered
`volatile`.

| Shape | Rule |
|---|---|
| object over object | merged key by key, recursively |
| scalar or array over anything | replaces it |
| absent key | leaves the baseline untouched |
| `null` | an ordinary value, **not** a deletion marker |
| `arguments` | merged **by `name`**, never by position — see below |

**Arguments merge by name.**

- An entry naming an argument the baseline has **augments** it, field by field. Fields the entry
  omits keep their discovered values.
- An entry naming an argument the baseline does **not** have is **rejected**. Liquers binds query
  parameters positionally, so a misspelled argument name would silently misbind.
- **Exception:** when the baseline carries no `arguments` key at all — no introspection ran — the
  declaration establishes the list. A baseline with `arguments: []` means *a function with no
  parameters* and is subject to the reject rule.
- Order comes from the baseline where one exists. A declaration may not reorder arguments.

**There is no removal.** A declaration cannot delete a discovered argument or field. If a function
parameter should not become a command argument, the host omits it in stage 1 — discovery is the
host's, and that is where the decision belongs.

**Composition is associative**, so declarations may be layered: a module-level default, then a
per-command declaration, then a per-argument refinement.

## 3. Conventions

Introspection reports the parameters a function has. Some of them are not command arguments: they
are the execution context, or the input state. A **convention** recognises those by name and moves
them out of `arguments` into the place they belong.

Conventions are owned here rather than by each integration, because the recognition rule is the same
in every language and re-implementing it per host is how two hosts come to disagree about what
`context` means.

### 3.1 When they apply

Stage 3 — **after** the merge, before defaults are derived. That ordering is deliberate: it means the
argument list is still complete while the declaration is merged, so an author who writes
`{ name: "context", label: "…" }` gets their entry matched by name rather than a confusing
"unknown argument" error. What the convention then does with that entry is the same whether it was
discovered or declared.

### 3.2 Two kinds of convention

They do different things and it is worth keeping them apart. **Structural conventions run first**, so
a `context` in first position is removed before the delivery rule looks at what is left.

**Structural** — changes the argument list.

| Convention | Rule | Effect |
|---|---|---|
| `context` | an argument named `context`, in any position | Removed from `arguments`; its position recorded at `registration.context`. It is **not** a `CommandMetadata` argument — matching `register_command!`, where a `context` parameter occupies no argument slot |

**Delivery** — fixes how the input state reaches the callable.

> **The first argument is always the state-derived argument.** Its *name* does not decide
> *whether* it is the state — it decides **how the state is delivered**.

This is the rule that makes a Python or JavaScript signature readable without ceremony: an author
writes `def repeat(value, count)` and gets the unwrapped value, `def summarise(df)` and gets whatever
`df` will one day mean, `def now(none)` and gets a source command.

### 3.2.1 The delivery modes

`liquers-core` records the mode; the integration performs it. The **meanings are normative** — every
integration must honour them identically, which is the whole reason the rule is owned here.

| Name | The callable receives | Can it fail? |
|---|---|---|
| `none`, `na` | **nothing** — the state is not passed. A *source* command | no |
| `state` | the `State` wrapper, so the callable reaches the metadata as well as the value | no |
| `value` | the value **unwrapped to the language-native form wherever the value bridge can**, falling back to the `Value` wrapper only where it cannot | no |
| `text` | the value through `ValueInterface::try_into_string` | **yes** — at call time |
| anything else | **reserved.** Interpreted as `value` today | no, today |

**`none` is `first_command`.** It matches `liquer`'s decorator of that name, including the part
worth remembering: such a command is still a perfectly ordinary command and may appear anywhere in a
query. A state reaching it is **ignored, not refused**.

**Reserved names are the extension point.** An unrecognised first-argument name is not an error; it
means `value` until something gives it meaning, **and it warns** (§3.2.4) so the author learns that
nothing yet delivers what the name suggests. `df` is the motivating case — a Python integration may
one day deliver a polars or pandas DataFrame for it, and declarations written today keep working
because `value` was always the fallback.

**`value` is not a new mechanism.** It delegates to the integration's existing value bridge (the
`VALUE` feature of the language integration guide). A Python `value` command receives a `str`, an
`int`, a `DataFrame` — whatever the bridge produces — and a `Value` object only for something the
bridge cannot unwrap. Receiving a wrapper for a plain string is a bridge defect, not a declaration
one.

**`text` is the only mode that can fail**, and it fails when the command *runs*, not when it is
declared: `try_into_string` returns a `Result` and not every value has a string form.

### 3.2.2 Declaring the mode instead of naming it

The mode may be set directly, which is how a host implements its own `first_command`-style
affordance without depending on a parameter name:

```yaml
registration: { state: none }     # a source command, whatever the first argument is called
```

A declared mode wins over the one derived from the name.

### 3.2.3 Where the rule applies

The rule interprets **a function's parameter list**. It therefore consumes an argument only when
introspection ran — when the baseline carried an `arguments` key. When a declaration introduces
arguments where none were discovered, they are the command's *public* arguments rather than a
function's parameters, and none of them is consumed.

A document may still say that its command takes a state, and there are two ways to do it:

```yaml
state_argument: { name: state }          # the metadata field, directly
registration: { state: value }           # the delivery mode, which implies one
```

Declaring the mode is usually the better of the two, because it says *how* the state arrives as well
as *that* it does. Either way no public argument is consumed, and neither draws the
"source command by omission" warning (§3.2.4) — the state has been stated.

### 3.2.4 Warnings

Conventions make decisions the author cannot see in the document. Three of them are silent and each
one has surprised somebody:

| Warning | When | Why it matters |
|---|---|---|
| **reserved delivery mode** | the first argument's name has no defined meaning — `df`, `frame`, `input` | It is being treated as `value`. That is the defined fallback, not a mistake, but an author who expected a DataFrame should learn that nothing yet delivers one |
| **context before state** | a `context` argument precedes the state | Removing it *shifts which argument becomes the state*. `def f(context, count)` makes `count` the state, which is rarely what was meant |
| **no introspection** | no introspection ran, the declaration supplied `arguments`, and neither `state_argument` nor `registration.state` was declared | This is a *source* command. If the author meant it to transform a state, nothing said so |

These are **warnings, never errors** — every one of them has a legitimate use, so failing would block
correct declarations to catch incorrect ones.

**They are collected, not printed.** `liquers-core` accumulates them and the host surfaces them:
`console.warn` in a browser, `warnings.warn` in Python, a log line in a service. A library that
printed them itself would be writing into a wasm build where nothing reads stderr, and would be
untestable besides.

```rust
let warnings = declaration.warnings();   // &[Warning] — never fatal
```

Warnings are de-duplicated, so re-running a stage does not multiply them.

### 3.3 Opting out

A function may genuinely have an ordinary argument called `context`. The declaration disables
conventions by name, or all of them:

```yaml
conventions: { context: false }   # keep an argument literally named "context"
conventions: false                # apply none
```

### 3.4 Adding conventions

The set is expected to grow — a leading `self` in Python, a variadic parameter recognised as
`multiple`, further delivery modes. A new convention is a **behaviour change for existing
declarations**, so it is added deliberately, with a test, and named in the tables above rather than
left implicit in an implementation. A new *delivery mode* additionally needs its meaning fixed
normatively, as §3.2.1 does for the three that exist, or two integrations will read it differently.

## 4. Mapping to `CommandMetadata`

Every declaration key is a `CommandMetadata` field except `registration` and `conventions`
(§3, §6), which are declaration-only. Apart from those the declaration adds no vocabulary
of its own, so a field added to `CommandMetadata` is declarable immediately with no change here.

### 4.1 Command level

| Key | Metadata field | Notes |
|---|---|---|
| `name` | `name` | **Required.** The only field with no default |
| `namespace`, `realm` | same | Empty means the root namespace / default realm |
| `label` | `label` | Derived from `name` when absent — §4 |
| `doc` | `doc` | Free text; hosts usually discover this from a docstring |
| `module` | `module` | Informational. Integrations set it to the language name |
| `filename` | `filename` | Suggested filename for the result |
| `volatile` | `volatile` | Defaults to `false`; forces re-execution |
| `cached` | `cached` | `false`: the output is not worth keeping for reuse, so the command runs inline and is never a predecessor boundary. Absent reads as `true` — [`REGISTER_COMMAND_FSD.md`](REGISTER_COMMAND_FSD.md) §metadata statements |
| `expires` | `expires` | Expiration specification; defaults to `never` |
| `payload_required` | `payload_required` | `none` or `required` |
| `presets`, `next` | same | UI affordances: ready-made parameter sets, suggested follow-on commands |
| `state_argument` | `state_argument` | Present means the command transforms an input state; absent means a *source* command. Raw `CommandMetadata` reads an omitted field the other way (the conventional `state` argument) and `null` as a source command, so the build stage writes an absent one as `null` |
| `arguments` | `arguments` | A list; merged by name — §2.1 |
| `definition` | `definition` | `Registered` (default), an `Alias` of another command — contract and validation in [`COMMAND_ALIASES.md`](COMMAND_ALIASES.md) — or a `Pipeline` (`!Pipeline {pipeline: […]}`), a pipeline command whose arguments are its placeholders ([`PIPELINES.md`](PIPELINES.md) §4) |
| `hints` | `hints` | **Usage** hints — how to *use* the command. Metadata; survives export; omitted when empty — §6 |
| `registration` | *(none)* | **Registration** hints — how to *register and call* it. Declaration-only, dropped at build — §6 |
| `conventions` | *(none)* | Declaration-only; disables conventions — §3.3 |

Not declarable: `metadata_version` and `impl_version`. `metadata_version` is computed by the
registry from stored metadata content. It is computed when a command is stored and refreshed for all
commands by `Environment::to_ref` after registration-time mutation and before the environment is
shared. `impl_version` is supplied at registration.

### 4.2 Argument level

| Key | `ArgumentInfo` field | Notes |
|---|---|---|
| `name` | `name` | **Required.** Also the merge key |
| `label` | `label` | Derived from `name` when absent — §4 |
| `description` | `description` | Prose explaining the argument (tooltip, help text); empty when absent and then not serialized |
| `type` | `argument_type` | `type` is an accepted spelling of `argument_type` |
| `default` | `default` | §3.3. Besides `!Value` and `!Query`, a default may be a pipeline: `!pipeline […]` (YAML) or `{"pipeline": …}` (JSON), planned as a link when it has a query form |
| `multiple` | `multiple` | Variadic: consumes every remaining action parameter. Must be the last query-consuming argument; it cannot be injected |
| `shape` | `shape` | How the parameters of a `multiple` argument form its value: absent for a plain list, `{tuples: [<type>, …]}` (2 to 4 scalar types), `map` (key and value pairs, values of the argument's type) or `json` (a JSON value). See `REGISTER_COMMAND_FSD.md` §Variadic Parameters |
| `columns` | `columns` | Names of a tuple's components; empty, or one per component |
| `injected` | `injected` | Supplied from the context, never from the query; may follow `multiple` |
| `gui_info` | `gui_info` | Preferred entry widget. The range hints take an optional `strict: true` (`!FloatSlider { min: 0.0, max: 1.0, step: 0.1, strict: true }`; omitted when false): the editor then clamps what the user enters. The planner never checks a GUI range |
| `hints`, `presets` | same | `hints` here are **usage** hints and reach the metadata — §6 |

**Argument types.** The canonical names are `string`, `int`, `int_opt`, `float`, `float_opt`,
`bool`, `any`, `none`, plus the enum forms. These aliases are also accepted, so a declaration written
against a host's own vocabulary parses: `str` and `text` for `string`, `integer` for `int`, `number`
for `float`, `boolean` for `bool`.

### 4.3 Argument defaults

A default may be written either in the canonical tagged form the exporter produces, or as a bare
value — the shorthand an author expects:

| Written | Means |
|---|---|
| `2`, `"hello"`, `true`, `[…]` | that value |
| `null` | a null value |
| `None` (the bare string) | *no default* — the absent-default marker |
| `!Value 2` / `{"Value": 2}` | that value, explicitly |
| `!Query "a/b"` | a default computed by evaluating a query |

The one trap: a default whose literal value is the **string** `"None"` must be written
`!Value 'None'`, because the bare spelling is how "no default" is represented.

## 5. How defaults are created

Stage 3 fills what is still absent after the merge. It **never** overwrites a value that discovery or
the declaration supplied, and it is idempotent.

Ordering is normative: **merge, then derive, then build.** Deriving before merging would make a
derived value indistinguishable from a declared one and would block the author's own.

### 5.1 Labels

A label is derived from the name. Both `snake_case` and `camelCase` are broken into words and the
first is capitalised, so an author who names a function idiomatically in their own language gets a
readable label without writing one:

```
split on '_' and at lower→upper boundaries; a run of capitals followed by a lowercase
letter splits before the last capital; lowercase each word unless it is all-capitals;
capitalise the first character of the result
```

| Name | Label |
|---|---|
| `to_text` | `To text` |
| `toText` | `To text` |
| `toHTML` | `To HTML` |
| `parseHTTPResponse` | `Parse HTTP response` |

The same rule derives an argument's label from its name.

### 5.2 Other defaults

| Field | Default |
|---|---|
| `volatile` | `false` |
| `cached` | absent (read as `true`) |
| `expires` | `never` |
| `payload_required` | `none` |
| `definition` | `Registered` |
| `namespace`, `realm`, `doc`, `module`, `filename` | empty |
| `presets`, `next`, `arguments`, `hints` | empty |
| argument `argument_type` | `any` |
| argument `gui_info` | a text field of width 40 |
| argument `multiple`, `injected` | `false` |

So the minimal declaration is a name:

```yaml
name: to_text
```

which builds a complete `CommandMetadata`: label `To text`, cacheable, non-volatile, never expiring,
no arguments, registered.

## 6. Hints — two kinds

Two different things are called hints, they answer different questions, and they must not share a
key.

| | **Usage hints** | **Registration hints** |
|---|---|---|
| Answer | how do I *use* this command? | how do I *register and call* this function? |
| Key | `hints` | `registration` |
| Lives in | `CommandMetadata` | the declaration only |
| Read by | UI, documentation, tooling | the language integration |
| Survives export | **yes** | **no** — dropped at build |
| Example | a slider range, a placeholder, a category | which form of the state the callable wants |

### 6.1 Usage hints — `hints`

Part of the metadata, exactly as they are today: `ArgumentInfo::hints` is documented as *"Free
dictionary of hints for the argument… e.g. to provide additional hints for the UI"*
(`command_metadata.rs:399-403`). They describe the command to whoever presents it, and they are
declared like any other metadata field.

```yaml
arguments:
  - name: count
    type: int
    hints: { placeholder: "how many times" }
```

Both levels carry them: `ArgumentInfo::hints` and `CommandMetadata::hints`, the same free map, so a
command with no arguments (an `export` with a toolbar `icon`) can be hinted too. A command-level
`hints` key is ordinary metadata and reaches the built command without a warning.

### 6.2 Registration hints — `registration`

Facts about calling the function: which form of the input state it wants, whether a variadic reaches
it spread or as one list, whether the result must be awaited, where the context parameter sits. Each
is meaningful in some languages and meaningless in others, so **`liquers-core` does not interpret
any of them.** It carries and merges them; the integration reads them back.

```yaml
name: repeat
arguments: [{ name: count, type: int }]
registration:
  javascript: { state: text, variadic: spread }
```

Namespace by integration, so two hosts declaring the same command cannot collide. Nothing is
reserved and nothing is validated, so a misspelled key is silently ignored — an integration that
cares should check for the keys it expects. Conventions (§3) also write here: that is where a
recognised `context` parameter's position ends up.

**Registration hints do not survive export.** A registry exported to `command_registry.yaml` carries
metadata only, so an environment rebuilt from an exported registry cannot recover how to call a
declared command. **An integration that replays registrations must retain the declaration, not the
metadata.** `liquers-web` already does this — `REGISTERED_SPECS` retains the declaration for exactly
this reason — so the requirement is not new, but it is now a rule rather than an accident.

## 7. Validation

Stage 4 reports, naming the command and where relevant the argument:

- an empty or missing `name`;
- an argument entry naming an argument that does not exist (§2.1);
- a `multiple` argument followed by another query-consuming argument, or one also marked `injected`;
- a `shape` on an argument that is not `multiple`, a `tuples` shape of fewer than 2 or more than 4
  components or with a component that is not a plain scalar type, and `columns` that do not match
  a `tuples` shape;
- a default that does not fit its declared type;
- an unrecognised argument type.

Global enum references are **not** resolved here — that needs the command registry, and it happens at
registration and at plan building, as it does for Rust commands.

`CommandDeclaration::check` returns every finding as an `IssueReport`; `build` refuses with that
report's `short_summary("Command metadata")`, so the compact error and the full report cannot
disagree. A document that does not deserialize into `CommandMetadata` is one error entry, naming
the command when the document has a `name`. An integration that shows its language a complete
report (`ENVIRON08`) calls `check` rather than parsing `build`'s message.

Unknown keys are ignored rather than refused, which matches existing behaviour but means a
misspelled field is silently dropped. Inside `hints` nothing can be checked at all, by construction.

## 8. What a language integration must do

The declaration is portable data; a callable is not. An integration performs a **handover**:

```
native declaration (JS object, Python kwargs, Starlark dict)
   │
   ├── the callable and anything else non-portable  →  the integration keeps it
   │
   └── the data part  →  declaration  →  merge, derive, build  →  CommandMetadata
```

Nothing non-portable crosses that line. What the integration does with the callable — how it
registers an executor, how it passes the state, how it invokes the function — is the integration's
own concern and is **outside this format**; `hints` is where it may record its answers.

An integration therefore owns: stage 1 (introspection), the handover, the callable, registration, and
dispatch. It shares: stages 2–4.

## 9. Worked example

A Python function, with the host discovering the signature:

```python
@command(label="Repeat text", arguments={"count": {"gui_info": {"IntegerSlider": {"min": 1, "max": 9}}}})
def repeat(state, count: int = 2, context=None):
    """Repeat the input text."""
```

**Stage 1** — introspection reports the parameters as it finds them, and recognises nothing:

```yaml
name: repeat
module: python
doc: Repeat the input text.
arguments:
  - { name: state }
  - { name: count, argument_type: int, default: !Value 2 }
  - { name: context }
```

**Stage 2** — the declaration merges over it. `label` is new; the `count` entry is matched by name
and augments the discovered argument, leaving its type and default untouched.

**Stage 3** — conventions apply. `context` is removed first (structural). `state` is then the first
of what remains, so it becomes `state_argument`, and its *name* selects the `state` delivery mode.
Both leave a trace in `registration`:

```yaml
name: repeat
label: Repeat text
module: python
doc: Repeat the input text.
state_argument: { name: state }
arguments:
  - { name: count, argument_type: int, default: !Value 2,
      gui_info: !IntegerSlider { min: 1, max: 9 } }
registration:
  state: state          # the delivery mode, from the first argument's name
  context: 2            # the parameter position to pass the context at
```

**Stage 4** — derived defaults: `count`'s label becomes `Count`, `expires`
becomes `never`, `definition` becomes `Registered`. The command's label was declared, so derivation
leaves it.

**Stage 5** — validation passes. The resulting `CommandMetadata` has **one** argument, `count`. The
`registration` block does not reach it; the Python integration reads it from the declaration and
knows how to deliver the state and where to pass the context.

`liquers-py`, the shipped Python integration, follows these stages with two differences of
surface. Its decorators (`liquers-py/python/liquers/_commands.py`) accept `name`, `namespace`,
`label`, `doc`, `filename`, `volatile` and `cached`, but not `arguments`, so a per-argument entry
such as the slider above cannot be declared from Python yet. And it passes the context
positionally at the parameter's own index, `repeat(state_value, count, ctx)`, computing that index
from the signature.

Two things to take from this. The discovered `int` and default `2` **survived** an entry that
mentioned neither — that is composition. And `state` and `context` never became command arguments,
so no query parameter is consumed by either — that is conventions.

## 10. Related documents

- [`REGISTER_COMMAND_FSD.md`](REGISTER_COMMAND_FSD.md) — the Rust compile-time counterpart
- [`COMMAND_REGISTRATION_GUIDE.md`](../guides/COMMAND_REGISTRATION_GUIDE.md) — registering commands in Rust
- [`LANGUAGE-INTEGRATION_GUIDE.md`](../guides/LANGUAGE-INTEGRATION_GUIDE.md) §COMMAND — what an integration must implement
- `specs/command_registry.yaml` — the exported metadata of every built-in command, in the same field vocabulary

## History

| Date | Change | Source |
|---|---|---|
| 2026-12-14 | `gui_info`: the optional `strict` field of the range hints. | `design/slider-range-enforcement/` |
| 2026-11-25 | Argument fields `shape` and `columns`, and their stage 4 rules. | `design/composite-variadic-arguments/` |
| 2026-11-04 | §4.1 `definition: Pipeline`; pipeline defaults (`!pipeline`). | phase-5, `design/composite-command-definition/` |
| 2026-10-18 | Reviewed against `liquers-py` (phase-5). §9: how the shipped Python integration differs from the worked example (no `arguments=` on its decorators; the context passed positionally). | `design/liquers-py/` (phase-5) |
| 2026-10-18 | §7: `CommandDeclaration::check` returns the full report; `build`'s refusal is its summary, and a deserialization failure is one entry. | `design/web-environ-validation-report/` |
| 2026-10-11 | §4 intro, §4.1 `hints`, §4.2 `description`, §6.1: command-level `hints` and argument `description` reach the metadata; the dropped-key warning for command `hints` (`WarningKind::DroppedKey`) is removed. | `design/command-metadata-descriptions-and-hints/` |
| 2026-10-11 | §4.1 `state_argument`: raw `CommandMetadata` now reads an omitted field as the conventional `state` argument and always writes a source command's `null`; a declaration keeps "absent means source" by building with explicit `null`. | `design/state-argument-serde-default` |
| 2026-10-10 | §4.1 and §5.2: `cached` (declarable with no pipeline change, as every metadata field is). | phase-5, `design/plan-policy/` |
| 2026-10-10 | §4.1 `definition` links the new alias reference. Only that row was checked. | phase-5, `design/command-alias-contract/` |
| 2026-10-07 | `cache` removed from the declarable keys and the defaults table: `CommandMetadata.cache` no longer exists (it was never read). A declaration that still carries it loads, and the key is ignored. §2.1's example uses `volatile`. | phase-5, `design/command-cache-flag/` |
| 2026-09-05 | Defined the query-consuming variadic-tail rule, the injected exception, and rejection of `multiple` combined with `injected`. | `design/variadic-metadata-tail-check` |
| 2026-08-31 | Reviewed command-version behavior against `CommandMetadataRegistry::refresh_metadata_versions` and the `Environment::to_ref` refresh boundary. | `design/refresh-command-metadata-versions/phase-5` |
| 2026-08-30 | §3.2.3 restated: a document declares its state with `state_argument` **or** `registration.state`, and an authored delivery mode is honoured rather than skipped. Corrects a case the first implementation did not cover, found by review on PR #50. | `design/command-declaration/` |
| 2026-08-30 | Promoted to `reference/` on implementation. The format is true at `HEAD`: `liquers-core::command_declaration`, with 54 unit tests and 5 integration tests, and `liquers-web` parses its declarations through it. | `design/command-declaration/` |
| 2026-08-29 | Drafted in the design folder, ahead of implementation, because the language-specific guides are to be built on it. | `design/command-declaration/` |
