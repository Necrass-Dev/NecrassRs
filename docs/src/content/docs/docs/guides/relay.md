---
title: Relay Connections & Global IDs
description: Implement Relay Cursor Connections, Global Object Identification, and batched nested connections with necrassrs::relay.
---

NecrassRs provides runtime helpers in `necrassrs::relay` for the
[Relay Cursor Connections](https://relay.dev/graphql/connections.htm) and
[Global Object Identification](https://graphql.org/learn/global-object-identification/)
specifications. Your SDL stays explicit: you declare `PageInfo`, `*Connection`,
`*Edge`, and `Node` directly in your schema files.

## Define Relay types in SDL

```graphql title="schema/schema.graphql"
interface Node {
  id: ID!
}

type PageInfo {
  hasPreviousPage: Boolean!
  hasNextPage: Boolean!
  startCursor: String
  endCursor: String
}

type Post implements Node {
  id: ID!
  title: String!
}

type PostEdge {
  cursor: String!
  node: Post!
}

type PostConnection {
  edges: [PostEdge!]!
  pageInfo: PageInfo!
}

type User implements Node {
  id: ID!
  name: String!
  posts(first: Int, after: String, last: Int, before: String): PostConnection!
}

type UserEdge {
  cursor: String!
  node: User!
}

type UserConnection {
  edges: [UserEdge!]!
  pageInfo: PageInfo!
}

type Query {
  users(first: Int, after: String, last: Int, before: String): UserConnection!
  node(id: ID!): Node
  nodes(ids: [ID!]!): [Node]!
}
```

## Opt into generic Connection result mapping

By default, `necrassrs-build` treats `*Connection`, `*Edge`, and `PageInfo` as
ordinary Object types so unrelated types ending in `Connection` (such as
`DbConnection`) are never affected. For standard Relay connections with only
`edges` and `pageInfo`, opt in from `build.rs` so resolvers can return
`necrassrs::relay::Connection<Node>` directly without hand-writing `edges`,
`pageInfo`, and `node` resolvers:

```rust title="build.rs"
fn main() -> Result<(), necrassrs_build::BuildError> {
    necrassrs_build::Builder::new("schema")
        .relay_connections(["UserConnection", "PostConnection"])
        .build()
}
```

If a connection or edge declares extra application fields (for example,
`totalCount: Int!` on `UserConnection`), omit it from `relay_connections` and
implement it as a normal application struct while still using the `necrassrs::relay`
validation and `PageInfo` helpers.

## Validate pagination arguments

`PaginationArgs` accepts generated `GraphQLInput<T>`, `Option<T>`, and plain `T`
values directly from `args`:

```rust
use necrassrs::relay::{Connection, Direction, Edge, PaginationArgs};

let direction = PaginationArgs::new()
    .first(args.first)
    .after(args.after)
    .last(args.last)
    .before(args.before)
    .validate()?
    .into_direction()?;

let limit = direction.effective_limit(20, 100);
let fetch = direction.fetch_limit(20, 100); // limit + 1 without overflowing
```

- `validate()` enforces Relay section 4.4 by rejecting negative `first` and `last`
  values while allowing `0` and preserving `first`+`last` combinations.
- `into_direction()` enforces strict single-direction pagination (`Direction::Forward`
  or `Direction::Backward`), rejecting `first`+`last`, `after`+`before`,
  `first`+`before`, and `last`+`after` so single-direction database queries never
  silently drop a boundary cursor.
- Both `ValidatedPagination` and `Direction` implement `Hash` and `Eq`, so you can
  embed them directly in per-request dataloader keys.

## Encode cursors and build PageInfo

Implement `necrassrs::relay::Cursor` with whichever encoding your application
prefers (plain prefix, hex, base64, etc.). NecrassRs adds no encoding dependency.

```rust
use necrassrs::relay::{Cursor, RelayError};

pub struct PostCursor(pub usize);

impl Cursor for PostCursor {
    fn encode(&self) -> String {
        format!("post:{}", self.0)
    }

    fn decode(raw: &str) -> Result<Self, RelayError> {
        let index = raw
            .strip_prefix("post:")
            .ok_or_else(|| RelayError::InvalidCursor("expected `post:<index>`".to_owned()))?
            .parse::<usize>()
            .map_err(|err| RelayError::InvalidCursor(err.to_string()))?;
        Ok(Self(index))
    }
}
```

Build connections from keyset (`limit + 1`) or offset queries:

- `Connection::from_keyset(&direction, edges, limit)` truncates the extra probe
  row, reverses backward rows to preserve forward edge order (Relay section 4.3),
  and populates `PageInfo`.
- `Connection::from_offset(edges, offset, total_count)` computes `has_previous_page`,
  `has_next_page`, `start_cursor`, and `end_cursor` from offset and total count.

## Global Object Identification

Use `GlobalId` to encode and decode `TypeName:local_id` pairs for `interface Node`,
`node(id: ID!)`, and `nodes(ids: [ID!]!)`. Decoding uses `split_once(':')`, so
colons inside `local_id` are preserved. Implement `GlobalIdCodec` if you want an
outer encoding such as base64.

```rust
use necrassrs::relay::GlobalId;

let global_id = GlobalId::new("User", "42")?;
let id: necrassrs::Id = global_id.to_id(); // "User:42"
let decoded = GlobalId::from_id(&id)?;
assert_eq!(decoded.type_name(), "User");
assert_eq!(decoded.local_id(), "42");
```

## Batch nested per-parent connections

Nested connections such as `users(first: 10) { edges { node { posts(first: 5) { ... } } } }`
need one window per parent. Store a per-request `dataloader::cached::Loader` in
your `Context` (see [Batch Loading](/docs/batch-loading/)) keyed by
`(parent_id, direction)` so all sibling `User.posts` calls batch into one windowed
query:

```rust
use std::collections::HashMap;
use dataloader::{BatchFn, cached::Loader};
use necrassrs::relay::{Connection, Direction};

impl BatchFn<(String, Direction), Result<Connection<Post>, String>> for PostsByAuthorBatcher {
    async fn load(
        &mut self,
        keys: &[(String, Direction)],
    ) -> HashMap<(String, Direction), Result<Connection<Post>, String>> {
        // Group keys by Direction and run one windowed SQL query (for example,
        // ROW_NUMBER() OVER (PARTITION BY author_id ...)) per distinct window.
        self.db.load_posts_windows(keys).await
    }
}
```

Inside `User.posts`, validate the arguments and call `try_load((self.local_id.clone(), direction))`.
Because `necrassrs` polls sibling list items in the same round, every parent `User`
in the page shares one batch invocation. For a complete compiling and tested
example covering nested connections, `node(id:)`, and `nodes(ids:)`, see
`crates/necrassrs/tests/relay_dataloader_example.rs`.

