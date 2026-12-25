---
title: How It Works
description: What NecrassRs generates, what you own, when resolvers run, and how state and errors flow.
---

Three ideas explain most NecrassRs code: a build has two outputs, data lives in
structs while work lives in resolvers, and state and failures each take two forms.

## Build pipeline and ownership

```text
schema/**/*.graphql               you write the public API
        │  cargo build
        ├─▶ OUT_DIR/necrassrs.rs  disposable: types, traits, dispatcher (`generated::*`)
        └─▶ src/resolvers.rs      yours: structs and stubs added in place
```

| Part                                      | Owner      | What a build does             |
| ----------------------------------------- | ---------- | ----------------------------- |
| `schema/`                                 | You        | Reads it; never writes to it  |
| `OUT_DIR/necrassrs.rs`                    | NecrassRs  | Regenerates it; never edit it |
| Signatures in `src/resolvers.rs`          | The schema | Updates them to match the SDL |
| Resolver bodies and private struct fields | You        | Preserves them                |
| `Context`, HTTP routes, and adapter setup | You        | Leaves them alone             |

To change the API, edit the SDL and run `cargo build`. The Rust compiler then
points to code that no longer matches.
[Organizing Resolver Files](/docs/resolver-files/) covers renames and deletions.

## Struct fields vs. resolvers

```graphql title="schema/schema.graphql"
type Query {
  task(id: ID!): Task
}
type Task {
  id: ID!
  title: String!
  assignee: Member
}
type Member {
  name: String!
}
```

For `Task`, the build declares a struct and a resolver stub. Lint attributes are
omitted here, and `assignee_id` is a private field you add yourself:

```rust title="src/resolvers.rs"
pub struct Task {
    pub id: necrassrs::Id,
    pub title: String,
    assignee_id: Option<String>, // yours; not in the schema
}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Task::assignee, C> for Task {
    type Output = Option<Member>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Task::assignee::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!() // replace: look up self.assignee_id
    }
}
```

- **Stored fields** are scalar and enum fields without arguments on non-root
  Objects, such as `id` and `title`. NecrassRs reads them from the struct.
- **Resolvers** handle everything else: root fields such as `Query::task`, fields
  with arguments, and fields returning an Object, Interface, or Union. A resolver
  runs only when the request selects its field.

## State and errors

State reaches a resolver through two parameters. `&self` is the parent value and
carries internal data such as `assignee_id`. `&C` is your `Context`, a `Sync` type
that your HTTP handler builds for each request to share database pools,
authentication state, and data loaders.

Failures also come in two kinds. Return `Err(ResolverError)` for expected ones,
such as a missing record or invalid input: the client gets a field error, and
null propagates according to the schema. Calling an `unimplemented!()` stub is a
programming bug, and the starter's `panic = "abort"` setting ends the process.

Next, build a server in the [Tutorial](/docs/tutorial/), then model related types
in [Objects & Resolvers](/docs/objects-and-resolvers/).
