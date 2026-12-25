---
title: Batch Loading
description: Avoid N+1 queries by storing per-request data loaders in your application-owned Context.
---

Field-level resolvers run once per parent object. In a query such as
`{ posts { id title author { id name } } }`, loading each post's author directly
from the database inside `Post.author` triggers one query for the posts and one
query per post (the N+1 problem).

NecrassRs solves this without adding a framework-owned loader or runtime
dependency. Because the executor polls sibling fields and list items in the same
round inside the request future (see
[Execution Model](/docs/execution-model/#batching-guarantee)), you can store a
yield-based loader crate such as [`dataloader`](https://crates.io/crates/dataloader)
in your per-request `Context`.

## Add a loader crate

Enable the Tokio runtime feature and disable default features so `async-std` is
not pulled in:

```toml
[dependencies]
dataloader = { version = "0.18", default-features = false, features = ["runtime-tokio"] }
```

## Implement a batcher and per-request Context

Implement `BatchFn` for each entity you want to batch, wrap it in
`dataloader::cached::Loader`, and construct a fresh `Context` for every request.
Because `BatchFn::load` returns a `HashMap<K, V>` where `V: Clone`, wrap
fallible lookups in `Result<Row, String>` (or your own cloneable error type) so
database failures become GraphQL field errors instead of panics:

```rust
use std::collections::HashMap;
use std::sync::Arc;

use dataloader::{BatchFn, cached::Loader};

#[derive(Clone)]
pub struct UserRow {
    pub id: String,
    pub name: String,
}

pub struct UserBatcher {
    db: Arc<DbPool>,
}

impl BatchFn<String, Result<UserRow, String>> for UserBatcher {
    async fn load(&mut self, keys: &[String]) -> HashMap<String, Result<UserRow, String>> {
        match self.db.find_users_by_ids(keys).await {
            Ok(rows) => rows
                .into_iter()
                .map(|row| (row.id.clone(), Ok(row)))
                .collect(),
            Err(err) => {
                let message = err.to_string();
                keys.iter()
                    .cloned()
                    .map(|key| (key, Err(message.clone())))
                    .collect()
            }
        }
    }
}

pub struct Loaders {
    pub users: Loader<String, Result<UserRow, String>, UserBatcher>,
}

pub struct Context {
    pub db: Arc<DbPool>,
    pub loaders: Loaders,
}

impl Context {
    pub fn new(db: Arc<DbPool>) -> Self {
        let users = Loader::new(UserBatcher {
            db: Arc::clone(&db),
        });
        Self {
            db,
            loaders: Loaders { users },
        }
    }
}
```

Build a new `Context` inside your HTTP handler for every incoming request:

```rust
async fn graphql(
    State(state): State<Arc<AppState>>,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    let context = Context::new(Arc::clone(&state.db));
    GraphQLResponse(
        necrassrs::execute(&state.schema, &request, &state.dispatcher, &context).await,
    )
}
```

## Call the loader from a resolver

Use `try_load` rather than `load` so a missing key in the batch result becomes a
`ResolverError` instead of panicking:

```rust
impl necrassrs::Resolver<crate::generated::fields::Post::author, crate::Context> for self::Post {
    type Output = self::User;

    async fn resolve(
        &self,
        context: &crate::Context,
        _args: crate::generated::types::Post::author::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let row = context
            .loaders
            .users
            .try_load(self.author_id.clone())
            .await
            .map_err(|_| necrassrs::ResolverError::new("author not found"))?
            .map_err(necrassrs::ResolverError::new)?;

        Ok(self::User {
            id: necrassrs::Id::from(row.id),
            name: row.name,
        })
    }
}
```

## Caching boundary

Loader caches must live only for the lifetime of a single request's `Context`.
Never store a `Loader` in shared application state or reuse it across requests:

- **Authorization isolation.** Different requests may belong to different users
  with different visibility rules. Sharing a loader cache across requests can
  leak unauthorized data.
- **Freshness and memory.** Request-scoped caches are dropped automatically when
  the request finishes, preventing stale reads and unbounded cache growth.

## Parameterized and paginated fields

When a batched field depends on GraphQL arguments (for example, nested
pagination arguments such as `first` and `after`), include those normalized
arguments in the loader key—for example `(parent_id, first, after)`—so different
argument combinations do not collide in the loader cache and can be grouped by
argument set inside `BatchFn::load`.
