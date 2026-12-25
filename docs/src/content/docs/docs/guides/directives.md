---
title: Schema Directives
description: Understand GraphQL schema directives and implement them in NecrassRs as typed Rust field middleware and input validators or transformers.
---

## What are schema directives?

In the [GraphQL specification (§2.13 Directives)](https://spec.graphql.org/September2026/#sec-Language.Directives):

> Directives provide a way to describe alternate runtime execution and type
> validation behavior in a GraphQL document.

GraphQL defines directives in two places:

- **Executable directives** appear in client queries to alter how an operation
  runs (for example, built-in `@skip` and `@include`).
- **Type-system (schema) directives** appear in the schema SDL itself (for
  example, built-in `@deprecated` and `@oneOf`, or custom directives such as
  `@hasRole(role: ADMIN)` and `@trim`).

As [§3.13 Type System Directives](https://spec.graphql.org/September2026/#sec-Type-System.Directives)
puts it:

> A GraphQL schema describes directives which are used to annotate various
> parts of a GraphQL document as an indicator that they should be evaluated
> differently by a validator, executor, or client tool such as a code generator.

In a schema-first server, writing `@hasRole(role: ADMIN)` in SDL without
runtime enforcement is a trap: the schema looks protected, but nothing checks
the rule. Repeating those checks inside every resolver body hides the policy
from the schema.

NecrassRs bridges this gap by turning custom schema directives into
**compile-time-checked Rust contracts** owned by your application in
`src/resolvers/directives.rs`:

| Directive role                    | Supported SDL locations                         | Rust trait                  | Typical use cases                                                    |
| --------------------------------- | ----------------------------------------------- | --------------------------- | -------------------------------------------------------------------- |
| **Field middleware**              | `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`       | `necrassrs::FieldDirective` | Authentication, authorization, auditing, caching, output transforms  |
| **Input validator / transformer** | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `necrassrs::InputDirective` | Trimming, normalization, length/format checks, I/O uniqueness checks |
| **Annotation-only**               | Any location (configured in `build.rs`)         | None                        | Tooling metadata (e.g. `@tag`) kept in `generated::SDL`              |
| **Codegen-only**                  | Any location (configured in `build.rs`)         | None                        | Build-time hints stripped from `generated::SDL` and introspection    |

Every applied custom directive must fall into one of these roles. An
unconfigured custom directive on an unsupported location fails the build so
policy declarations are never silently ignored.

For a single selected field, execution runs in this order:

```text
Argument coercion & defaults
  -> InputDirective (ARGUMENT_DEFINITION -> nested INPUT_FIELD_DEFINITION)
  -> FieldDirective (INTERFACE -> OBJECT -> FIELD_DEFINITION, outermost first)
  -> Field Resolver / Stored field read / Subscription source stream creation
```

## Field middleware (`FieldDirective`)

Declare the directive and apply it to Object fields, Object types, or
Interfaces:

```graphql title="schema/schema.graphql" ins={1-2,9,15-16,20}
directive @hasRole(role: Role!) on FIELD_DEFINITION | OBJECT | INTERFACE
directive @uppercase on FIELD_DEFINITION

enum Role {
  USER
  ADMIN
}

interface Node @hasRole(role: USER) {
  id: ID!
}

type User implements Node {
  id: ID!
  name: String! @uppercase
  salary: Int! @hasRole(role: ADMIN)
}

type Query {
  user: User! @hasRole(role: USER)
}
```

Run `cargo build`. NecrassRs creates `src/resolvers/directives.rs` and declares
`pub mod directives;` in `src/resolvers.rs`:

```text
src/
├── resolvers.rs
└── resolvers/
    └── directives.rs
```

For each applied runtime directive, synchronization generates a struct and an
`::core::unimplemented!()` skeleton. Replace the generated stubs with your policy
implementations (which may hold application state such as JWT keys or a cache
client):

```rust title="src/resolvers/directives.rs" del={7-8,14-16,21,32-33,39-43} ins={1-3,9-10,17-19,22-26,34-35,44-48}
use crate::AppContext;
use crate::generated::directives;
use crate::generated::types::Role;

pub struct HasRole;

impl<C: Sync, F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<crate::generated::directives::hasRole, F, C, O> for self::HasRole
impl<F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<directives::hasRole, F, AppContext, O> for HasRole
{
    async fn around<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::hasRole as necrassrs::Directive>::Args,
        _next: necrassrs::Next<'a, O>,
        context: &'a AppContext,
        args: &'a <directives::hasRole as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        ::core::unimplemented!()
        if !context.has_role(&args.role) {
            return Err(necrassrs::ResolverError::new("Forbidden")
                .with_extension("code", "FORBIDDEN"));
        }
        next.run().await
    }
}

pub struct Uppercase;

impl<C: Sync, F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<crate::generated::directives::uppercase, F, C, O> for self::Uppercase
impl<F: necrassrs::FieldMarker + 'static>
    necrassrs::FieldDirective<directives::uppercase, F, AppContext, String> for Uppercase
{
    async fn around<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::uppercase as necrassrs::Directive>::Args,
        _next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        ::core::unimplemented!()
        _context: &'a AppContext,
        _args: &'a <directives::uppercase as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, String>,
    ) -> Result<String, necrassrs::ResolverError> {
        Ok(next.run().await?.to_uppercase())
    }
}
```

- Returning `Err(ResolverError)` without calling `next.run().await`
  short-circuits the field before the inner directive or resolver runs.
- Generic implementations over `O: Send` apply to any field output, including
  stored fields and subscription root fields.
- Type-restricted implementations (such as `O = String` for `@uppercase`, or
  `O: Clone + Send + Sync + 'static` for caching) are checked at compile time
  at every application site. Applying a directive to an unsupported field type
  fails compilation.
- Directive arguments are constant SDL literals constructed once per
  application site.

## Input validators and transformers (`InputDirective`)

Declare directives on `ARGUMENT_DEFINITION` or `INPUT_FIELD_DEFINITION` to
normalize or reject inputs before field middleware and resolvers execute:

```graphql title="schema/schema.graphql" ins={1-2,5-6}
directive @trim on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
directive @maxLen(max: Int!) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION

input CreateUserInput {
  name: String! @trim @maxLen(max: 32)
  nickname: String @trim
}

type Mutation {
  createUser(input: CreateUserInput!): User!
}
```

Replace the generated `InputDirective` stubs in `src/resolvers/directives.rs`
for the exact generated Rust types your directive supports:

```rust title="src/resolvers/directives.rs" del={3-4,9-11,16,40-41,46-48,53} ins={5,12-14,17-18,22-36,42,49-51,54-60}
pub struct Trim;

impl<C: Sync, T: Send>
    necrassrs::InputDirective<crate::generated::directives::trim, T, C> for self::Trim
impl necrassrs::InputDirective<directives::trim, String, AppContext> for Trim
{
    async fn apply<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::trim as necrassrs::Directive>::Args,
        _value: &'a mut T,
        _context: &'a AppContext,
        _args: &'a <directives::trim as necrassrs::Directive>::Args,
        value: &'a mut String,
    ) -> Result<(), necrassrs::ResolverError> {
        ::core::unimplemented!()
        *value = value.trim().to_owned();
        Ok(())
    }
}

impl necrassrs::InputDirective<directives::trim, necrassrs::GraphQLInput<String>, AppContext>
    for Trim
{
    async fn apply<'a>(
        &'a self,
        _context: &'a AppContext,
        _args: &'a <directives::trim as necrassrs::Directive>::Args,
        value: &'a mut necrassrs::GraphQLInput<String>,
    ) -> Result<(), necrassrs::ResolverError> {
        if let necrassrs::GraphQLInput::Value(text) = value {
            *text = text.trim().to_owned();
        }
        Ok(())
    }
}

pub struct MaxLen;

impl<C: Sync, T: Send>
    necrassrs::InputDirective<crate::generated::directives::maxLen, T, C> for self::MaxLen
impl necrassrs::InputDirective<directives::maxLen, String, AppContext> for MaxLen
{
    async fn apply<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::maxLen as necrassrs::Directive>::Args,
        _value: &'a mut T,
        _context: &'a AppContext,
        args: &'a <directives::maxLen as necrassrs::Directive>::Args,
        value: &'a mut String,
    ) -> Result<(), necrassrs::ResolverError> {
        ::core::unimplemented!()
        if value.len() > args.max as usize {
            return Err(necrassrs::ResolverError::new(format!(
                "Value exceeds max length {}",
                args.max
            )));
        }
        Ok(())
    }
}
```

- Nullable sites receive `necrassrs::GraphQLInput<T>`, so a directive can
  distinguish an omitted value (`Undefined`), an explicit `null` (`Null`), and
  a supplied value (`Value(T)`), and can even populate a missing value.
- Returning `Err(ResolverError)` skips field middleware and the resolver,
  producing an execution error at the field with `extensions.inputPath` set to
  the argument or nested input-field path (for example `["input", "name"]` or
  `["items", 1, "name"]`).
- Directives on nested, recursive, `@oneOf`, or list-wrapped input objects
  run on every occurrence.

## Wire directives into the dispatcher

When a schema applies one or more runtime directives, `generated::dispatch`
defines a `Directives` struct and `SchemaDispatcher::new` requires it as its
final argument:

```rust title="src/main.rs" del={1} ins={2-8}
let dispatcher = generated::dispatch::SchemaDispatcher::new(resolvers::Query);
let dispatcher = generated::dispatch::SchemaDispatcher::new(
    resolvers::Query,
    generated::dispatch::Directives {
        hasRole: resolvers::directives::HasRole,
        uppercase: resolvers::directives::Uppercase,
    },
);
```

Schemas with no runtime directives keep the existing `SchemaDispatcher::new`
signature without a `Directives` parameter.

## Execution semantics

- **Ordering.** Directives wrap each field from outermost to innermost in this
  order: implemented `INTERFACE` directives (for interfaces declaring that
  field), then `OBJECT` directives, then `FIELD_DEFINITION` directives, each
  preserving SDL declaration order. Input directives run before field
  middleware.
- **Stored fields.** Directives on stored scalar or enum fields keep the field
  as a parent struct field rather than converting it to a `Resolver`. When
  `next.run().await` runs, the generated dispatcher clones the stored value
  into `O` (custom scalars used on directive-wrapped stored fields must
  implement `Clone`). Short-circuiting before `next.run().await` skips reading
  `Stored::Unselected`.
- **Subscriptions.** Field directives on subscription root fields wrap
  source-stream creation (`O = necrassrs::SourceStream<'stream, T>`), not
  individual emitted events.
- **Introspection.** Runtime directive definitions remain in `generated::SDL`
  and appear in `__schema.directives`.

## Annotation-only and codegen-only directives

Switch from `necrassrs_build::build` to `necrassrs_build::Builder` in
`build.rs` when your schema includes non-runtime directives:

```rust title="build.rs" del={2} ins={3-6}
fn main() -> Result<(), necrassrs_build::BuildError> {
    necrassrs_build::build("schema")
    necrassrs_build::Builder::new("schema")
        .annotation_directive("tag")
        .codegen_directive("batch")
        .build()
}
```

- **Annotation-only** directives have no runtime effect and remain in
  `generated::SDL` and introspection.
- **Codegen-only** directives have no runtime implementation and are stripped
  from `generated::SDL` and introspection.
- Omit the leading `@` when passing directive names to `Builder`; built-in
  directives (`deprecated`, `specifiedBy`, `oneOf`, `skip`, `include`) are
  handled automatically and cannot be reconfigured.

See [Build Configuration](/docs/build-configuration/) and
[Organizing Resolver Files](/docs/resolver-files/#directive-modules) for
synchronization and ownership rules.
