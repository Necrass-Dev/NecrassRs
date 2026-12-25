---
title: Context & Errors
description: Supply per-request state to resolvers with application-owned Context, return structured GraphQL field errors with ResolverError, and understand null propagation vs. unimplemented stubs.
---

Resolvers need two things that the schema does not describe: access to your
application's state, and a way to report failure. Context provides the first and
`necrassrs::ResolverError` the second.

The examples use this schema:

```graphql title="schema/schema.graphql"
type Query {
  task(id: ID!): Task
}

type Task {
  id: ID!
  title: String!
  assignee: Member
  author: Member!
}

type Member {
  id: ID!
  name: String!
}
```

## Application-owned Context

Context is a type you define. NecrassRs requires only that it is `Sync` and that
every resolver behind one `SchemaDispatcher` accepts the same Context type. The
runtime borrows your value; it never creates or clones it.

A typical Context combines shared resources with facts about the current request:

```rust title="src/main.rs"
pub struct Context {
    pub db: Arc<Database>,
    pub member_id: Option<String>,
}
```

Build it in the HTTP handler. Here `Database` and `authenticate` are your own
code: a cheaply shared data-access handle, and a function that verifies the
request's credentials and returns the member ID.

```rust title="src/main.rs"
use std::sync::Arc;

use axum::{extract::State, http::HeaderMap};
use necrassrs::{Schema, Valid};
use necrassrs_axum::{GraphQLRequest, GraphQLResponse};

struct AppState {
    schema: Valid<Schema>,
    dispatcher: generated::dispatch::SchemaDispatcher<resolvers::Query>,
    db: Arc<Database>,
}

async fn graphql(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    let context = Context {
        db: Arc::clone(&state.db),
        member_id: authenticate(&headers),
    };
    GraphQLResponse(necrassrs::execute(&state.schema, &request, &state.dispatcher, &context).await)
}
```

Keep the schema, dispatcher, and connection pool in `AppState`. Create anything
tied to one caller for each request, including data loaders, whose caches must
not outlive the request. See [Batch Loading](/docs/batch-loading/) for loaders
and [HTTP Integration](/docs/http-integration/) for Axum and Actix Web handlers.

## Concrete and generic Context parameters

Generated stubs are generic over Context:

```rust title="src/resolvers.rs (generated)"
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Task::assignee, C> for self::Task {
```

A resolver that never reads Context can stay generic. To read a Context field,
remove `<C: Sync>` and name your type:

```rust title="src/resolvers.rs"
impl necrassrs::Resolver<crate::generated::fields::Task::assignee, crate::Context> for self::Task {
    type Output = Option<self::Member>;

    async fn resolve(
        &self,
        context: &crate::Context,
        _args: crate::generated::types::Task::assignee::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let Some(assignee_id) = &self.assignee_id else {
            return Ok(None);
        };
        let row = context
            .db
            .find_member(assignee_id)
            .await
            .map_err(|_| necrassrs::ResolverError::new("Could not load the assignee"))?;

        Ok(row.map(|row| self::Member {
            id: necrassrs::Id::from(row.id),
            name: row.name,
        }))
    }
}
```

`assignee_id` is a private, application-owned field on `Task`; see
[Objects & Resolvers](/docs/objects-and-resolvers/#passing-internal-data-through-the-parent).

Generic and concrete resolvers can coexist. Once your Context type is settled,
you can bind it everywhere, including the root markers:

```rust title="src/resolvers.rs"
#[allow(non_snake_case)]
impl crate::generated::resolvers::QueryResolver<crate::Context> for self::Query {}
```

Stubs generated after that change use `crate::Context` instead of `C`.

The `&crate::Context` reference is valid for the whole request, or for the life of
the response stream in a subscription. Resolvers run concurrently and share it,
so mutable state in Context needs a lock, an atomic, or another synchronized type.

## Returning domain errors

Return `ResolverError` when a field cannot produce its value. `new` sets the
message, and `with_extension` adds machine-readable data:

```rust title="src/resolvers.rs"
impl necrassrs::Resolver<crate::generated::fields::Query::task, crate::Context> for self::Query {
    type Output = Option<self::Task>;

    async fn resolve(
        &self,
        context: &crate::Context,
        args: crate::generated::types::Query::task::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        if context.member_id.is_none() {
            return Err(necrassrs::ResolverError::new("Sign in to view tasks")
                .with_extension("code", "UNAUTHENTICATED"));
        }

        let row = context.db.find_task(args.id.as_str()).await.map_err(|_| {
            necrassrs::ResolverError::new("Task storage is unavailable")
                .with_extension("code", "UNAVAILABLE")
                .with_extension("retryAfterSeconds", 30)
        })?;

        Ok(row.map(|row| self::Task {
            id: necrassrs::Id::from(row.id),
            title: row.title,
            assignee_id: row.assignee_id,
            author_id: row.author_id,
        }))
    }
}
```

An unauthenticated request receives:

```json
{
  "errors": [
    {
      "message": "Sign in to view tasks",
      "locations": [{ "line": 1, "column": 3 }],
      "path": ["task"],
      "extensions": { "code": "UNAUTHENTICATED" }
    }
  ],
  "data": { "task": null }
}
```

Execution adds `locations` and `path`. An extension value can be anything that
converts into `necrassrs::JsonValue`, such as a string, number, or boolean.
Setting the same key again replaces the earlier value.

Clients see the message and extensions exactly as you write them. Log a database
error on the server and return a message that is safe to publish, as the
`map_err` call above does. NecrassRs does not define error codes, so choose names
and keep them stable.

A missing record does not have to be an error. This resolver returns `Ok(None)`
for an unknown ID because `Query.task` is nullable. Return an error when the
client needs to know why the value is absent.

## How SDL nullability shapes partial responses

`Task.assignee` is nullable and `Task.author` is not. The same failure affects
them differently.

If the `assignee` resolver fails, only that field becomes `null`:

```json
{
  "errors": [{ "message": "Could not load the assignee", "path": ["task", "assignee"] }],
  "data": { "task": { "title": "Write the guide", "assignee": null } }
}
```

If the `author` resolver fails, `null` is not allowed there, so it moves up to the
nearest nullable ancestor. Here that is `task`, and `title` is lost with it:

```json
{
  "errors": [{ "message": "Could not load the author", "path": ["task", "author"] }],
  "data": { "task": null }
}
```

Both examples omit `locations`. If every ancestor were non-null, the response
would contain `"data": null`. The error path still names the field that failed. A
stored field such as `title: String!` behaves the same way when its parent
supplies `Stored::Error`.

Use `!` when an Object is meaningless without the field, and leave a field
nullable when it depends on something that can fail separately. See
[Null propagation](/docs/execution-model/#null-propagation).

## ResolverError, stubs, and panics

NecrassRs does not turn panics into GraphQL errors:

| Situation                                              | Use             | Result                                |
| ------------------------------------------------------ | --------------- | ------------------------------------- |
| Invalid input that the schema cannot express           | `ResolverError` | Field error; the server keeps running |
| Missing record, when the client must know why          | `ResolverError` | Field error; the server keeps running |
| Rejected authentication or authorization               | `ResolverError` | Field error; the server keeps running |
| Database or upstream service failure                   | `ResolverError` | Field error; the server keeps running |
| Field not implemented yet (`::core::unimplemented!()`) | Generated stub  | Panic; the process ends               |
| Programming bug, such as a broken internal assumption  | Panic           | Panic; the process ends               |

The process ends because the starter project sets `panic = "abort"` in its Cargo
profiles. See [Build Configuration](/docs/build-configuration/#cargo-setup).

Avoid `unwrap()` and `expect()` on anything that depends on a request or an
external service. Convert the failure with `map_err` and `?` instead. Before you
deploy, search `src/resolvers.rs` and its modules for `unimplemented!()`: a client
that selects such a field stops the process.
