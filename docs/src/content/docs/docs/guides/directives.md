---
title: Schema Directives
description: Implement custom GraphQL schema directives as typed Rust field middleware and input validators/transformers, and configure annotation-only or codegen-only directives.
---

Custom schema directives declared on `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`,
`ARGUMENT_DEFINITION`, and `INPUT_FIELD_DEFINITION` in SDL generate typed Rust
contracts that your application implements:

- **Field directives** (`FIELD_DEFINITION`, `OBJECT`, `INTERFACE`) wrap field
  resolution in SDL order for authentication, authorization, auditing, caching,
  and output transformation.
- **Input directives** (`ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`)
  validate and normalize coerced arguments and input-object fields before field
  middleware and resolvers run.

Every applied custom directive must be handled explicitly: either as a runtime
field directive, an annotation-only directive, or a codegen-only directive.
Unconfigured custom directives on unsupported locations fail the build so
policy declarations are never silently ignored.

## Declare a field directive in SDL

Declare the directive and apply it to Object fields (Query, Mutation,
Subscription, or non-root Object types):

```graphql
directive @hasRole(role: Role!) on FIELD_DEFINITION
directive @uppercase on FIELD_DEFINITION

enum Role {
  USER
  ADMIN
}

type User {
  name: String! @uppercase
  salary: Int! @hasRole(role: ADMIN)
}

type Query {
  user: User! @hasRole(role: USER)
}
```

## Build the directive scaffold

Run `cargo build` after applying a runtime directive. NecrassRs creates
`src/resolvers/directives.rs` and declares `pub mod directives;` in
`src/resolvers.rs`:

```text
src/
├── resolvers.rs
└── resolvers/
    └── directives.rs
```

For each applied runtime directive, synchronization generates a struct and an
`unimplemented!()` `FieldDirective` skeleton. Edit these implementations to
hold application state (such as JWT verifiers or cache clients) and enforce
your policy:

```rust title="src/resolvers/directives.rs"
use crate::AppContext;
use crate::generated::directives;
use crate::generated::types::Role;

pub struct HasRole;

impl<F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<directives::hasRole, F, AppContext, O> for HasRole
{
    async fn around<'a>(
        &'a self,
        context: &'a AppContext,
        args: &'a <directives::hasRole as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        if !context.has_role(&args.role) {
            return Err(necrassrs::ResolverError::new("Forbidden")
                .with_extension("code", "FORBIDDEN"));
        }
        next.run().await
    }
}

pub struct Uppercase;

impl<F: necrassrs::FieldMarker + 'static>
    necrassrs::FieldDirective<directives::uppercase, F, AppContext, String> for Uppercase
{
    async fn around<'a>(
        &'a self,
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

## Wire directives into the dispatcher

When a schema applies one or more runtime directives, `generated::dispatch`
defines a `Directives` struct and `SchemaDispatcher::new` requires it as its
final argument:

```rust title="src/main.rs"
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
  preserving SDL declaration order.
- **Input directives.** Input directives implement `necrassrs::InputDirective<D, T, C>`
  against the exact generated Rust type at the application site (such as
  `String` or `necrassrs::GraphQLInput<String>`). They run after coercion and
  defaults, and before the field middleware chain and resolver. Returning `Err`
  attaches `extensions.inputPath` (when not already set) and skips field
  middleware and the resolver. Directives on nested, recursive, or list-wrapped
  input objects run on every occurrence.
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

Use `necrassrs_build::Builder` in `build.rs` when your schema includes
non-runtime directives:

```rust title="build.rs"
fn main() -> Result<(), necrassrs_build::BuildError> {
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
