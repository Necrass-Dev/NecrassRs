---
title: Type Mappings
description: GraphQL-to-Rust type mappings, custom scalars, input presence, defaults, OneOf, and recursive inputs.
---

NecrassRs generates Rust argument and result types from your GraphQL SDL. This
page describes those types and the values a resolver receives. For practical
usage patterns, see [Objects & Resolvers](/docs/objects-and-resolvers/) and
[Arguments & Inputs](/docs/arguments-and-inputs/). For a complete web server
example, follow the [Tutorial](/docs/tutorial/).

The generated API currently supports built-in and custom scalar results, enum
results, ordinary and OneOf input objects, owned Object results, Interface and
Union results, nullable and list forms, recursive input and Object relationships,
and generated query, mutation, and subscription routing. Borrowed Object results
remain unsupported.

## Rust mappings

| SDL                   | Rust                             |
| --------------------- | -------------------------------- |
| `Int!`                | `i32`                            |
| `Float!`              | `f64`                            |
| `String!`             | `String`                         |
| `Boolean!`            | `bool`                           |
| `ID!`                 | `necrassrs::Id`                  |
| Custom `DateTime!`    | `crate::resolvers::DateTime`     |
| Nullable input `Int`  | `GraphQLInput<i32>`              |
| Nullable result `Int` | `Option<i32>`                    |
| Input `[Int]`         | `GraphQLInput<Vec<Option<i32>>>` |
| Input `[Int]!`        | `Vec<Option<i32>>`               |
| Input `[Int!]`        | `GraphQLInput<Vec<i32>>`         |
| Input `[Int!]!`       | `Vec<i32>`                       |
| Result `[Int]`        | `Option<Vec<Option<i32>>>`       |
| Result `[Int]!`       | `Vec<Option<i32>>`               |
| Result `[Int!]`       | `Option<Vec<i32>>`               |
| Result `[Int!]!`      | `Vec<i32>`                       |

`GraphQLInput` is available from `necrassrs`. Generated field argument structs
live at `generated::types::<Object>::<field>::Args`; generated enums and input
objects live under `generated::types`.

Subscription root fields use the same input and result mappings.
`Subscriber::Output` is one event's field value; `Subscriber::resolve` returns
`Result<SourceStream<'a, Self::Output>, ResolverError>`. See
[Subscription Console](/docs/subscription-console/) for a complete source and response-stream example.

List items have no undefined state. Input singleton coercion applies recursively:
for `[[Int]]`, the input `3` becomes `[[3]]`. Enum literals are unquoted, as in
`status: CLOSED`; JSON enum variables use strings, such as `{"status":"CLOSED"}`.
Quoted GraphQL enum literals and unknown enum members are rejected.

`Id` preserves supplied string contents, including leading zeros, and serializes
results as strings. Integer inputs are accepted. `Int` enforces signed 32-bit
bounds. JSON variable numbers with an empty fractional part are treated as
integers; a GraphQL floating-point literal remains a different literal kind.
Non-finite Float results produce execution errors; nullable list items preserve
valid siblings and report the failed item's index.

A Float input, whether a literal or a variable and whether written in integer or
floating-point notation, is rounded to the nearest `f64`; for example,
`9007199254740993.0` arrives as `9007199254740992.0`. Only a value that overflows
to infinity, such as `1e400`, is rejected: a literal produces a request error,
and a variable fails JSON parsing of the request body. To round correctly,
NecrassRs enables the serde_json `float_roundtrip` feature. Cargo feature
unification applies it to every use of serde_json in your application, and
serde_json documents it as roughly twice as slow at parsing floats.

## Custom scalars

Each SDL custom scalar maps to one application-owned type under
`crate::resolvers`. NecrassRs generates an editable string-backed scaffold, then
uses the same type in input and result positions. The `GraphQLInput<T>`,
`Option<T>`, and `Vec<T>` wrappers shown above compose around that type according
to the SDL nullability and list shape.

The scalar implementation separately converts GraphQL literals, JSON variable
values, and resolver results. NecrassRs does not infer validation from a name
such as `DateTime`. See [Custom Scalars](/docs/custom-scalars/) for the generated
file, conversion trait, default handling, and synchronization rules.

## Composite results

Synchronization declares one Rust struct under `crate::resolvers` for each
non-root GraphQL Object in SDL. Interface and Union results use concrete
generated enums whose variants hold those structs. Nullability and lists use
the same `Option<T>` and `Vec<T>` wrappers as scalar results.

| SDL result               | Resolver output example              |
| ------------------------ | ------------------------------------ |
| `Operator!`              | `Operator`                           |
| `Operator`               | `Option<Operator>`                   |
| `[Operator!]!`           | `Vec<Operator>`                      |
| Interface `Person!`      | `generated::types::Person`           |
| Union `SearchResult!`    | `generated::types::SearchResult`     |
| Opt-in `UserConnection!` | `necrassrs::relay::Connection<User>` |

Conforming `*Connection` types explicitly opted in through
`necrassrs_build::Builder::relay_connection` (or `relay_connections`) map to
`necrassrs::relay::Connection<Node>`, their edge types to `necrassrs::relay::Edge<Node>`,
and `PageInfo` to `necrassrs::relay::PageInfo` without generating application-owned
structs or pass-through field resolvers. See
[Relay Connections & Global IDs](/docs/relay/).

Argument-free scalar and enum fields on non-root Objects (including nullable and
list wrappers) are **stored fields** read directly from the parent struct by the
generated dispatcher. All root fields, fields with arguments, and fields
returning an Object, Interface, or Union use a `necrassrs::Resolver<Field, Context>`
(or `Subscriber`) implementation. Recursive Object relationships remain finite
because composite fields still resolve one level at a time.
See the [Personnel Management System](/docs/personnel-management/) for a complete
Object, Interface, and Union example.

## Stored fields and child selection

Stored fields default to their plain mapped Rust type `T` (such as `String` or
`Option<necrassrs::Id>`). Wrap a stored field in `necrassrs::Stored<T>` when its
computation can fail independently or should be skipped when unselected:

```rust
pub enum Stored<T> {
    Value(T),
    Error(ResolverError),
    Unselected,
}
```

- `Stored::Value(v)` and a plain `T` complete identically to a resolver return value.
- `Stored::Error(err)` reports the error and its extensions at the stored field's
  own response path and follows normal null propagation.
- `Stored::Unselected` records that the parent skipped an unselected field. If the
  dispatcher reads `Unselected` for a field that was selected, it emits a field
  error at that path without panicking.

The generated `Args` of every field whose named output type is an Object,
Interface, or Union exposes an inherent `selection()` method returning
`&necrassrs::Selection`. Call `args.selection().contains::<generated::fields::Object::field>()`
to check whether an immediate child field is selected on the returned value.
For Interface or Union results, pass a field marker of a concrete Object type;
the result matches the executor's exact field collection (fragments, type
conditions, aliases, `@skip`, `@include`, and variables) and is shared across
items of a list result. Nested lookahead beyond immediate children is not exposed.

## GraphQLInput

GraphQL distinguishes an input that was not supplied from an input explicitly
set to `null`. "No value" is therefore ambiguous: the caller may have omitted
the input entirely, or supplied `null` as its value. A supplied non-null value
is a third state. Resolvers need to preserve all three meanings.

Nullable arguments and ordinary nullable input-object fields use the
`necrassrs::GraphQLInput<T>` enum:

```rust
pub enum GraphQLInput<T> {
    Undefined,
    Null,
    Value(T),
}
```

For a nullable input field `nickname: String` with no default:

| GraphQL input literal             | Meaning                                      | Rust value                                             |
| --------------------------------- | -------------------------------------------- | ------------------------------------------------------ |
| `{}`                              | The caller did not supply `nickname`.        | `GraphQLInput::Undefined`                              |
| `{ nickname: null }`              | The caller explicitly supplied a null value. | `GraphQLInput::Null`                                   |
| `{ nickname: "Tachibana Sheri" }` | The caller supplied a non-null string.       | `GraphQLInput::Value(String::from("Tachibana Sheri"))` |

GraphQL has no `undefined` input literal. `Undefined` represents absence: an
argument or input-object field is missing, or a variable has no entry in the JSON
variables object, with no applicable default supplying a value. A JSON entry
whose value is `null` is present and explicitly null.

An empty string, an empty list, zero, and `false` are supplied values, not omitted
inputs or nulls. When valid for the declared type, they become `Value(T)` just
like any other non-null value.

This matters when an application interprets an optional field as an update.
A resolver can treat `Undefined` as "leave the existing nickname unchanged",
`Null` as "clear the nickname", and `Value(name)` as "set the nickname to name".
These are application decisions; NecrassRs preserves the distinction so your
resolver can make them.

`Option<T>` only has `None` and `Some(T)`. Mapping both omission and explicit null
to `None` would lose the caller's intent. `GraphQLInput<T>` adds the separate
`Undefined` state while keeping `Null` and the supplied `T` in `Value(T)` distinct.

These states describe the value **after defaults and coercion**, not the original
request spelling. Omission can become `Value(T)` when a default supplies a value,
or `Null` when that default is null. Explicit null does not activate a default.
Non-null inputs reject null, and omission is an error when no applicable default
supplies a value. Nullable results use `Option<T>` because output values have no
undefined state.

### Input presence and defaults

Given this schema:

```graphql
enum Status {
  OPEN
  CLOSED
}

input Filter {
  status: Status = OPEN
  limit: Int
  next: Filter
  children: [Filter!]
}

type Query {
  statuses(filter: Filter = {}): [Status!]!
}
```

The `statuses` resolver receives these values:

| Input                                  | Resolver value                                          |
| -------------------------------------- | ------------------------------------------------------- |
| Omit `filter`                          | `Value(Filter { ... })`, from the argument default `{}` |
| Omit `status` inside a supplied filter | `Value(Status::OPEN)`, from the field default           |
| Supply `status: null`                  | `Null`; the default does not replace explicit null      |
| Omit `limit`                           | `Undefined`, because it has no default                  |
| Supply `limit: null`                   | `Null`                                                  |
| Supply `limit: 5`                      | `Value(5)`                                              |

A variable default applies when that variable is absent. An explicit null variable
does not activate its default. An absent argument variable permits an applicable
argument default. Unknown input fields are rejected before resolver dispatch.

## OneOf inputs

A `@oneOf` input object accepts exactly one of its fields:

```graphql
input Locator @oneOf {
  id: ID
  name: String
}
```

`Locator` is generated as an enum with `id(Id)` and `name(String)` variants. The
selected payload has no `GraphQLInput` wrapper. Exactly one non-null entry is
required: `{id: "001"}` is valid, while `{}`, `{id: null}`, and
`{id: "001", name: "Sheri"}` are invalid. OneOf schema fields cannot be non-null
or have defaults. A variable used directly as a member value must have a compatible
non-null variable type.

## Recursive inputs

An input object can refer to itself:

```graphql
input Filter {
  next: Filter
  children: [Filter!]
}
```

Here `next` uses `GraphQLInput<Box<Filter>>`; `children` uses
`GraphQLInput<Vec<Filter>>`. Lists already provide indirection. The generator
boxes nullable singular edges within recursive components, including mutual
recursion and OneOf payloads. Non-null and non-cyclic edges stay inline.
Recursive OneOf payloads use `Box<T>`, without another presence wrapper. GraphQL
schema and default-cycle validation are separate from this Rust layout analysis.
