---
title: "GraphiQL"
---

GraphQL schema introspection is enabled by default in `necrassrs::execute`. It returns metadata from the validated Reed schema through `__schema` and `__type`, including the supported generated schema's fields, arguments, and type references. `__typename` remains available as part of ordinary GraphQL execution.

An application may disable schema introspection for a handler with `execute_with_options`:

```rust
use necrassrs::{ExecutionOptions, execute_with_options};

let response = execute_with_options(
    &state.schema,
    &request,
    &state.dispatcher,
    &context,
    ExecutionOptions {
        introspection: false,
        ..Default::default()
    },
).await;
```

The application chooses this server-side setting. A disabled `__schema` or `__type` selection returns a GraphQL request error without invoking application resolvers. Disabling introspection does not replace authentication or field-level authorization.

## Built-in pages and application-owned routes

Register the page only where it should be available. The application still owns the route, GraphQL handler, and per-request Context:

```rust
use axum::{Router, middleware, routing::get};
use necrassrs_axum::{graphiql_html, negotiate_response};

let app = Router::new().route("/graphql",
    get(graphql).post(graphql).route_layer(middleware::from_fn(negotiate_response)));
let app = if development {
    app.route("/graphiql", get(|| async { graphiql_html("/graphql") }))
} else {
    app
};
```

`graphiql_html(endpoint_url)` sets the URL used for both schema introspection and ordinary GraphQL requests. A same-origin path such as `/graphql` needs no additional CORS setup. An absolute URL on another origin requires that endpoint to permit browser cross-origin requests. The helper only returns an HTML response; it does not create another GraphQL endpoint or server.

The page is self-contained: GraphiQL, React, the editor and its workers, styles, and fonts are bundled into the crate and inlined in the response, so the browser loads no code from other origins and needs no network access beyond the endpoint. The response is large, about 7 MB before compression; add a compression layer to the UI route when it is served over a slow network. The page carries its own Content Security Policy, which allows only its inlined script and the editor workers that script starts. The policy leaves requests unrestricted so that an absolute endpoint on another origin keeps working. A Content Security Policy that the application adds to the UI route must allow inline styles, `blob:` workers, and `data:` fonts.

The axum-server example and projects created by `necrass init` serve GraphiQL on GET `/graphiql` by default. The page sends requests to `/graphql`, which accepts GET queries and POST requests. Remove or gate the `/graphiql` handler before deployment when the UI should be unavailable. This route choice is independent of introspection: the runtime allows introspection by default. An application that wants production introspection disabled must use `execute_with_options` in its GraphQL handler.

Actix provides the same built-in page through `necrassrs_actix::graphiql_html`. Register an application-owned UI route separately from its GraphQL endpoint:

```rust
use actix_web::{App, web};
use necrassrs_actix::graphiql_html;

// `graphql` is the application's GraphQL handler.
let app = App::new()
    .service(web::resource("/api/graphql").route(web::post().to(graphql)))
    .route("/graphiql", web::get().to(|| async { graphiql_html("/api/graphql") }));
```

Both helpers return the same page and escape the configured endpoint. UI registration does not change the runtime's introspection setting. The [Actix consumer example](https://github.com/Necrass-Dev/NecrassRs/blob/main/examples/actix-server/README.md) also serves the built-in UI on GET `/graphiql`, with GraphQL execution on `/graphql`. HTTP content negotiation applies to the GraphQL endpoint, not the HTML page.
