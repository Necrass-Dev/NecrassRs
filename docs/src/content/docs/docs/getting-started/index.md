---
title: "What is NecrassRs?"
description: An SDL-first GraphQL server framework that turns your schema into Rust resolver contracts.
---

NecrassRs is an SDL-first GraphQL server framework for Rust. You write the public
API in GraphQL Schema Definition Language (SDL), and ordinary Cargo builds turn
it into Rust types and resolver traits for you to implement.

## Why SDL-first in Rust?

Frontend and backend developers need to read the same API contract: what data
is available, how it is shaped, and which values can be null. SDL expresses that
contract in GraphQL's own language, so nobody has to infer it from Rust code.

The work is split in two:

- **NecrassRs** generates Rust contracts from the schema with `necrassrs-build`,
  keeps the declarations in `src/resolvers.rs` in step with it, and executes
  requests. The Rust compiler reports resolvers that no longer match the schema.
- **Your application** owns the business logic, the per-request `Context`, and
  the HTTP server.

## At a glance

Define a field in SDL:

```graphql title="schema/schema.graphql"
type Query {
  hello(name: String!): String!
}
```

`cargo build` adds the matching declaration to your resolver source, and you
write the body:

```rust title="src/resolvers.rs"
pub struct Query;

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for Query {}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::hello, C> for Query {
    type Output = String;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Query::hello::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(format!("Hello, {}", args.name))
    }
}
```

The query `{ hello(name: "Sheri") }` returns
`{"data":{"hello":"Hello, Sheri"}}`. This is the project that `necrass init`
creates; the [Quickstart](/docs/quickstart/) runs it.

## Key features

- **SDL-first API contract.** Fields, arguments, types, and nullability come from
  the schema. Rust code is never synchronized back into SDL.
- **Generation inside Cargo.** Schema changes take effect on the next
  `cargo build`, with no separate codegen command. Your resolver bodies are
  preserved; see [How It Works](/docs/how-it-works/) and
  [Organizing Resolver Files](/docs/resolver-files/).
- **Stored fields and typed async resolvers.** Plain data lives in Rust struct
  fields. Fields that need arguments or a lookup get async resolvers with
  generated argument types.
- **Schema directives and predictable batching.** Custom
  [directives](/docs/directives/) become typed Rust middleware. Sibling resolvers
  are first polled in the same round, so a
  [data loader](/docs/batch-loading/) can combine their lookups.
- **Application-owned HTTP integration.** Axum and Actix Web adapters convert
  requests and responses. You keep control of routes, middleware, and shared
  state; see [HTTP Integration](/docs/http-integration/).

## Current support

NecrassRs is pre-1.0 and under active development.

| Area                      | Supported                                                                                                                                                       | Not supported                                                           |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| Types and inputs          | Built-in and custom scalars, enums, ordinary and `@oneOf` input objects, omitted/null/value states with `GraphQLInput`, and nullable, list, and recursive forms | —                                                                       |
| Output types              | Owned Objects with stored fields and child selection lookahead, Interfaces, and Unions                                                                          | Borrowed Object results                                                 |
| Operations and middleware | Query, Mutation, and Subscription routing, custom field and input directives, per-tick batching, and optional `tracing` spans                                   | Built-in subscription network transports; your application supplies one |

These pages describe the current source checkout. For a released version, use its
[docs.rs API reference](https://docs.rs/necrassrs/).

## Namesake

NecrassRs is named after [Eblana Dublin (Necrass)](https://www.youtube.com/watch?v=X7vXSke1xFw), an operator in the game Arknights.

## Special Thanks

Special thanks to [XiNiHa](https://xiniha.dev/#about) for his contributions to NecrassRs: sparking the initial idea by highlighting gaps in Rust’s GraphQL ecosystem, introducing tonic as a valuable reference point, creating solid-relay, and continually helping shape the API through thoughtful discussions.

## Next steps

1. [Quickstart](/docs/quickstart/): install the CLI, run a server, and send a
   request.
2. [How It Works](/docs/how-it-works/): learn what is generated, what you own, and
   when resolvers run.
3. [Tutorial](/docs/tutorial/): build a GraphQL server step by step.
4. [Objects & Resolvers](/docs/objects-and-resolvers/): model your own data and
   the relationships between types.
