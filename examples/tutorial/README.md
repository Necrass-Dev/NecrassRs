# Tutorial example

This is the completed Axum project from the [NecrassRs tutorial](https://necrass.rs/docs/tutorial/). It is a small task board with stored `Task` and `Member` fields, a `Task.assignee` resolver, and mutations that change an in-memory board through a per-request Context.

Run it from the workspace root:

```sh
cargo run -p tutorial
```

GraphQL requests are served at <http://127.0.0.1:3000/graphql> over GET and POST. GraphiQL is available at <http://127.0.0.1:3000/graphiql>.

The board starts with two tasks and resets when the server restarts.
