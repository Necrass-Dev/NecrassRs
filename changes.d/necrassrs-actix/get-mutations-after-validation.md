---
priority: -10
---
 -  Changed how GET mutations are rejected. The adapter no longer parses the
    document on its own before execution; execution parses it with the
    configured `ExecutionOptions`, validates it, and rejects a selected
    mutation with 405 and `Allow: POST`. The 405 response now has a GraphQL
    request error body instead of an empty one. A GET mutation that fails to
    parse, including one over the configured `token_limit`, now receives 400;
    one that fails validation receives 422; and one that accepts only
    `text/event-stream` receives 406. All of these received 405 before.
    Applications that convert the runtime `Response` with their own code
    instead of `GraphQLResponse` should map
    `Response::is_mutation_not_allowed` to 405 with `Allow: POST`; otherwise
    the rejection keeps their request-error status, and the mutation still
    does not run. [[#98]]

[#98]: https://github.com/Necrass-Dev/NecrassRs/issues/98
