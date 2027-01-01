---
title: Testing
description: Test GraphQL schemas and resolvers in process with execute and subscribe, and verify HTTP boundaries when needed.
---

Because NecrassRs separates runtime execution from HTTP adapters, you can test
queries, mutations, and subscriptions directly in process without starting a
server. In an SDL-first workflow, this keeps the edit-test loop fast: update
the schema, write a test against `necrassrs::execute` or `necrassrs::subscribe`,
and implement the resolver until it passes.

## Test queries and mutations in process

Build the validated schema from `generated::SDL` and wire your root resolvers
into `generated::dispatch::SchemaDispatcher`. Pass the same `ExecutionOptions`
that your server uses so tests run under the same limits and settings.

```rust
#[cfg(test)]
mod tests {
    use necrassrs::{JsonMap, Request, Response, Schema};
    use serde_json::json;

    use crate::{Context, generated, options, resolvers};

    async fn run_graphql(request: &Request, context: &Context) -> Response {
        let schema = Schema::parse_and_validate(generated::SDL, "embedded.graphql").unwrap();
        let dispatcher = generated::dispatch::SchemaDispatcher::new(
            resolvers::Query,
            resolvers::Mutation,
        );
        necrassrs::execute_with_options(
            &schema,
            request,
            &dispatcher,
            context,
            options::execution_options(),
        )
        .await
    }

    #[tokio::test]
    async fn query_with_variables_succeeds() {
        let context = Context::seeded_for_test();
        let mut variables = JsonMap::new();
        variables.insert("id", "2".into());

        let request = Request::new("query GetTask($id: ID!) { task(id: $id) { title } }")
            .with_operation_name("GetTask")
            .with_variables(variables);

        let response = run_graphql(&request, &context).await;
        assert!(!response.has_errors(), "unexpected errors: {response:?}");
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            json!({ "data": { "task": { "title": "Implement the resolvers" } } }),
        );
    }
}
```

`Response` implements `serde::Serialize` and `std::fmt::Debug`. Use
`serde_json::to_value(&response)` to assert the serialized GraphQL payload, and
format `{response:?}` in assertion messages for diagnostics. The `Debug` output
is for diagnostics only and is not a serialization or parsing format.

## Assert request and execution errors

`Response` distinguishes errors that prevented execution (syntax, validation,
operation selection, variable coercion) from field errors produced by resolvers:

- `response.is_request_error()` is `true` when execution did not start (`data` is omitted).
- `response.is_execution_error()` is `true` when execution ran and recorded one or more field errors.
- `response.has_errors()` is `true` for either case.
- `response.errors()` returns `&[GraphQLError]` for quick checks on error count and messages.

```rust
#[tokio::test]
async fn request_and_resolver_errors_are_classified() {
    let context = Context::seeded_for_test();

    let invalid = run_graphql(&Request::new("{ unknownField }"), &context).await;
    assert!(invalid.is_request_error(), "expected request error: {invalid:?}");
    assert_eq!(invalid.errors().len(), 1);
    assert!(invalid.errors()[0].message.contains("unknownField"));

    let failed = run_graphql(
        &Request::new(r#"mutation { completeTask(id: "404") { id } }"#),
        &context,
    )
    .await;
    assert!(failed.is_execution_error(), "expected execution error: {failed:?}");
    assert_eq!(failed.errors()[0].message, "Task not found");
    assert_eq!(serde_json::to_value(&failed).unwrap()["data"], serde_json::Value::Null);
}
```

Check `response.errors()` when verifying error counts or messages. Serialize
with `serde_json::to_value(&response)` when asserting full response shape,
including `data`, `path`, `locations`, and `extensions`.

## Test subscriptions in process

Call `necrassrs::subscribe` (or `subscribe_with_options`) to start a
subscription and consume events with `futures_util::StreamExt`. Startup returns
`Result<ResponseStream<'_>, Response>`, and each item yielded by the stream is
`Result<Response, SubscriptionError>`.

```rust
#[tokio::test]
async fn subscription_emits_events() {
    use futures_util::StreamExt;
    use necrassrs::{Request, Schema};
    use serde_json::json;

    let schema = Schema::parse_and_validate(generated::SDL, "embedded.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        resolvers::Mutation,
        resolvers::Subscription,
    );
    let context = Context::seeded_for_test();
    let request = Request::new("subscription { taskUpdated { id title } }");

    let mut stream = necrassrs::subscribe(&schema, &request, &dispatcher, &context)
        .await
        .expect("subscription should start");

    // Trigger an event through your application's Context or broadcast channel.
    let first = stream
        .next()
        .await
        .expect("expected first event")
        .expect("event should not terminate the stream");

    assert!(!first.has_errors(), "unexpected event error: {first:?}");
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        json!({ "data": { "taskUpdated": { "id": "1", "title": "Updated" } } }),
    );
}
```

See [Subscriptions](/docs/subscriptions/#handle-errors-and-termination) for how
startup errors, per-event `FieldError` responses, and terminal `SourceError`
values behave.

## Organize test files

Where you place tests depends on your crate layout and how `necrassrs-build`
scans `src/resolvers.rs`:

- **Inside `src/resolvers.rs` or its submodules:** `necrassrs-build` rejects
  conditional `#[cfg(...)]` modules during resolver discovery (see
  [Organizing Resolver Files](/docs/resolver-files/)), except plain `#[cfg(test)]`
  modules (inline `#[cfg(test)] mod tests { ... }` or external
  `#[cfg(test)] mod tests;`). Compound conditions such as `#[cfg(all(test, ...))]`
  are still rejected. Keep pure domain logic in ordinary Rust functions tested
  here, and use `execute` or `subscribe` for GraphQL behavior.
- **Separate module directory under `src/` (binary crate):** `necrassrs new`
  creates a binary crate (`src/main.rs` only). To keep tests in their own
  directory without adding `src/lib.rs`, declare `#[cfg(test)] mod tests;` in
  `src/main.rs` and place test files under `src/tests/`. Because these files are
  not reachable from `src/resolvers.rs`, `necrassrs-build` does not inspect or
  modify them, and tests can still access `generated`, `resolvers`, and `Context`.
- **Cargo's top-level `tests/` directory:** `necrassrs-build` does not inspect
  `tests/`. However, Cargo integration tests can only import items exported from
  a library target. To write in-process GraphQL tests in `tests/`, move
  `generated`, `resolvers`, `options`, and `Context` into `src/lib.rs` (making
  them `pub`) and have `src/main.rs` call into the library.

## Verify HTTP boundaries when needed

In-process tests bypass the web framework. Add a thin HTTP integration test
through your adapter when verifying behavior that lives at the HTTP boundary:

- Building `Context` from request headers, cookies, or auth middleware
- Content negotiation via `negotiate_response` and `Accept` headers
- Rejecting mutations over `GET` with `405`
- Route wiring such as keeping `/graphql` and `/graphiql` separate

In Axum, drive the router directly with `tower::ServiceExt::oneshot` (or use
`actix_web::test` in Actix):

```rust
#[tokio::test]
async fn graphql_http_endpoint_returns_json() {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let response = app()
        .oneshot(
            Request::post("/graphql")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "query": "{ tasks { id } }" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["errors"].is_null());
}
```

See [HTTP Integration](/docs/http-integration/) for adapter setup and
[GraphQL over HTTP](/docs/graphql-over-http/) for status-code and media-type
rules.
