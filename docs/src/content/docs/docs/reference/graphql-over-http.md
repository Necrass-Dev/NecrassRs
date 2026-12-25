---
title: GraphQL over HTTP
description: HTTP request and response contracts, specification coverage, and transport limitations.
---

The maintained Axum and Actix Web adapters serve single-response GraphQL requests
over HTTP. This page describes the current source checkout against the
[GraphQL over HTTP September 2026 edition](https://http-spec.graphql.org/September2026/).
Published package versions may differ. This is a support contract, not a claim
that every normative clause or deployment configuration has been verified.

See [HTTP Integration](/docs/http-integration/) for route registration, middleware, and
application-owned Context construction.

## Responsibilities

| Layer                       | Responsibility                                                                                           |
| --------------------------- | -------------------------------------------------------------------------------------------------------- |
| `necrassrs` and Reed        | Parse and validate GraphQL, select operations, coerce inputs, execute resolvers, and complete responses. |
| `necrassrs-http`            | Select response representations from `Accept` preferences.                                               |
| Axum and Actix adapters     | Extract HTTP requests, reject unsupported delivery, and convert runtime responses to HTTP.               |
| Application and HTTP server | Own routes, authentication, Context, body and header limits, timeouts, TLS, and middleware.              |

HTTP is separate from the GraphQL execution contract. The runtime does not own a
server or depend on an HTTP framework. A proxy or framework can reject a request
before the GraphQL adapter receives it.

## Request support

The following table maps implemented behavior to the released specification.
`MUST`, `SHOULD`, and `MAY` describe the cited requirements, not test results.

| Specification                                                                                                                                                                      | Requirement                                                                     | Adapter behavior                                                                                                                                                                    |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [§3 Serialization](https://http-spec.graphql.org/September2026/#sec-Serialization-Format), [§4.4 POST](https://http-spec.graphql.org/September2026/#sec-POST)                      | MUST support UTF-8 JSON POST requests                                           | Both adapters accept `Content-Type: application/json`, including `charset=utf-8`.                                                                                                   |
| [§4.1 Request](https://http-spec.graphql.org/September2026/#sec-GraphQL-over-HTTP-Request), [§4.4.1 JSON encoding](https://http-spec.graphql.org/September2026/#sec-JSON-Encoding) | Required string `query`; typed optional fields; MUST ignore unknown properties  | Object envelopes are required. `operationName` is a string; `variables` and `extensions` are objects. Optional `null` values are treated as absent. Unknown properties are ignored. |
| [§4.3 GET](https://http-spec.graphql.org/September2026/#sec-GET)                                                                                                                   | GET support is optional; supported GET requests MUST use URL-encoded parameters | Queries are supported on GET routes in the examples and starters. `variables` and `extensions` are JSON-encoded URL parameters. Empty optional parameters are treated as absent.    |
| [§4.3 GET](https://http-spec.graphql.org/September2026/#sec-GET)                                                                                                                   | MUST NOT execute mutations via GET; 405 is recommended                          | After parsing and validation, a selected mutation is rejected with `405`, `Allow: POST`, and GraphQL `errors` before variables are coerced or a resolver runs.                      |
| [§5.1 Body](https://http-spec.graphql.org/September2026/#sec-Body)                                                                                                                 | MUST support GraphQL JSON responses and respect supported `Accept` priorities   | Both JSON representations are supported; see [Media types](#media-types).                                                                                                           |
| [§5.4 Status codes](https://http-spec.graphql.org/September2026/#sec-Status-Codes)                                                                                                 | Distinguish request errors from execution results                               | Request errors use the applicable 4xx status. Execution results use 200 or 294 as described below.                                                                                  |

The adapters validate the shape of `extensions` but do not pass its contents into
the runtime `Request`. Accepting an extension object does not implement persisted
documents or other extension protocols. JSON array envelopes are rejected;
request batching is not provided.

## Media types

- Send JSON bodies with `Content-Type: application/json`.
- Prefer `Accept: application/graphql-response+json`. Legacy `application/json`
  responses remain supported.
- Quality weights (`q`), repeated header values, wildcards, and explicit `q=0`
  exclusions are respected. Equal quality prefers GraphQL JSON.
- Missing `Accept` selects legacy JSON. Malformed preferences or no acceptable
  supported representation produce `406` before GraphQL execution.
- Runtime responses include `Vary: Accept`. Successful responses, including 294,
  retain the selected JSON media type.
- A non-2xx GraphQL response switches to GraphQL JSON when the client accepts
  legacy JSON but not GraphQL JSON, following §5.1. If both are acceptable and
  legacy JSON has higher priority, that preference remains effective.
- Framework extraction failures retain their own error representation when
  ordinary JSON is acceptable. They are not relabeled as GraphQL responses.

Axum requires the `negotiate_response` route middleware for negotiation. Without
it, `GraphQLResponse` uses `application/json`; its status classification is
unchanged. Actix's responder reads the request headers directly. See the
[framework setup instructions](/docs/http-integration/#using-an-adapter).

The adapters serialize UTF-8 JSON but do not explicitly append `charset=utf-8`
to GraphQL response content types. The specification defaults these media types
to UTF-8 and recommends explicitly indicating the encoding in responses.

## Status and error contract

| Condition                                                             | HTTP status           | Response behavior                                 |
| --------------------------------------------------------------------- | --------------------- | ------------------------------------------------- |
| Error-free execution, including an empty data object                  | 200                   | GraphQL `data`, no `errors`                       |
| Execution errors with partial data or `data: null`                    | 294                   | GraphQL `data` and `errors`                       |
| GraphQL document syntax error                                         | 400                   | GraphQL `errors`, no `data`                       |
| GraphQL validation, operation selection, or variable coercion failure | 422                   | GraphQL `errors`, no `data`                       |
| Malformed JSON body                                                   | 400                   | Framework extraction error                        |
| Missing or incorrectly typed request fields, non-object envelopes     | 422                   | Framework extraction error                        |
| Missing or unsupported request Content-Type                           | 415                   | Framework extraction error                        |
| Body exceeds configured JSON limit                                    | 413                   | Framework extraction error                        |
| URI exceeds the parser limit in the HTTP/1.1 regression case          | Axum: 414; Actix: 400 | Framework parser error                            |
| No acceptable response representation or malformed Accept             | 406                   | Empty HTTP error response                         |
| Selected mutation over GET                                            | 405                   | GraphQL `errors`, no `data`, with `Allow: POST`   |
| Subscription sent to single-response JSON execution                   | 406                   | GraphQL `errors`, no `data`; no source is created |

Request errors omit `data`. A completed execution can contain `data: null` after
non-null propagation and still uses 294, not a request-error status. Resolver
messages, locations, alias-aware paths, and error extensions are preserved.

A GET request goes through the same steps, in the order of the
[graphql-http](https://github.com/graphql/graphql-http/blob/main/src/handler.ts)
reference implementation: an unacceptable `Accept` receives 406 before the
document is read; the document is then parsed with the `ExecutionOptions` limits
(400), validated with its operation selected (422), and only then is a selected
mutation rejected with 405, before variables are coerced. A GET mutation that
fails to parse or validate therefore receives 400 or 422, and one sent with only
`Accept: text/event-stream` receives 406. Execution never runs a mutation over GET.

### HTTP 294 and compatibility

Both `application/graphql-response+json` and `application/json` use 294 for
execution errors, including when `Accept` is absent. This replaces the previous
200 behavior; error-free responses remain 200. There is no legacy status mode.

This follows §5.4's explicit 294 recommendation and §5.1's legacy-client rule:
process the request normally and change the media label for 2xx responses. The
released document is internally inconsistent: §5.4.1 still describes 200 for
execution errors, and the non-normative §6.1 recommends 294 only alongside
GraphQL JSON. NecrassRs follows the normative status and legacy-labeling rules
for both JSON representations.

The specification defines 294 as a custom code, not an IETF-standardized status.
Its [partial-success discussion](https://http-spec.graphql.org/September2026/#sec-Partial-success)
explains the observability motivation and infrastructure compatibility concerns.
Clients should accept the 2xx class rather than requiring exactly 200 and still
inspect GraphQL `errors`. Review status allowlists, caching rules, dashboards,
and retry policies when upgrading; 294 does not indicate that a mutation is safe
to retry. Match the numeric status rather than an HTTP reason phrase.

## Limitations and deployment boundaries

The oversized-URI difference is below the adapter boundary. In the locked
`actix-http 3.18.9` HTTP/1.1 path, URI conversion errors become generic 400
responses before routing. The corresponding Hyper path used by Axum distinguishes
URI overflow and returns 414. Correcting Actix's mapping requires changes below
the GraphQL handler or enforcement at an earlier server boundary. The existing
TCP regression covers this specific overflow case, not every request size or
protocol version.

Body limits use Axum's `DefaultBodyLimit` and Actix's `JsonConfig`; the
specification does not prescribe one universal byte limit. Application error
handlers can change responses. Header-size rejection (431), slow requests (408),
authentication failures, and proxy-generated errors must be verified for the
actual server configuration. The adapter suite is not evidence of every such
deployment behavior.

Reed validates the whole executable document before `operationName` selects an
operation. To bound repeated validation of shared fragments, it rejects a document
when cumulative weighted visits across operations exceed the larger of 2,048
visits or eight times its physical node count. The count includes selections,
directives, arguments, and nested input values. The same limit applies
separately to checking that fields selected into one response name can merge.
That check counts the selections it visits, including a fragment expanded again
under each parent that selects its own fields next to the spread, a copy of each
field selected on an interface or union for every object type that selects the
same response name, and the argument values it compares. A valid GraphQL
document can
therefore be rejected for excessive validation work. Applications can set the
multiplier with [`ExecutionOptions`](https://docs.rs/necrassrs/latest/necrassrs/struct.ExecutionOptions.html);
the minimum remains 2,048, and requests cannot change either setting. CLI-created
services define these options in `src/options.rs`. This is a GraphQL validation
error: the maintained adapters return 422 with `errors` and no `data`. HTTP body
limits remain independent.

Reed also bounds the selection depth of every operation and fragment, including
unused fragments, after fragment spreads are composed. A definition's own
selection set has depth 1, and each nested selection set entered through a
field, an inline fragment, or a fragment spread adds one level. A document whose
depth exceeds 500 is rejected before the rest of validation runs, with a single
`too much recursion` error. This is a GraphQL validation error: the maintained
adapters return 422 with `errors` and no `data`. The limit is fixed; neither
applications nor requests can change it.

An operation that selects `__schema` or `__type` may nest at most two of the
introspection list fields `fields`, `inputFields`, `interfaces`, and
`possibleTypes` by default, because the introspection schema is recursive and
each nested list can multiply the response size. Nesting is counted through
inline fragments and fragment spreads, including spreads that `@skip` or
`@include` would omit and ordinary fields with these names. A deeper operation
is rejected before introspection or resolvers run, with a
`Maximum introspection depth exceeded` error. This is a GraphQL request error:
the maintained adapters return 422 with `errors` and no `data`. Applications
can set `introspection_list_depth_limit` with `ExecutionOptions`; requests
cannot change it.

Before validation, the request parser stops after 15,000 lexical tokens by
default, matching Apollo Router's `parser_max_tokens`. Whitespace, commas,
comments, and lexical errors count as tokens. A document that exceeds the
limit is a syntax error: the maintained adapters return 400 with `errors` and no
`data`. Applications can set `token_limit` with `ExecutionOptions`; requests
cannot change it.

A document that fails parsing or validation returns at most 100 errors by
default. Each undefined field, unknown argument, or syntax error otherwise adds
its own error, so a short document repeating one invalid selection could produce
a response many times its size. Once the limit is reached, further errors are
discarded as they are found and the last returned error is
`too many errors; additional errors were omitted`. An error for an exceeded
token, recursion, or validation-work limit is kept in place of other errors, so
the reason for such a rejection is always reported. The status code does not
change: the maintained adapters return 400 for syntax errors and 422 for
validation errors, with `errors` and no `data`. Applications can set
`request_error_limit` with `ExecutionOptions`; requests cannot change it.

During execution, each response may pass at most 64 MiB of argument work to
resolvers by default. Work approximates the memory that coerced argument values
occupy: each null, scalar, or enum costs 256, each list or input object costs
320, each input object field adds 32, and each string adds its length in bytes.
Input object fields filled in from default values count like provided ones, so
a small literal such as `{}` can cost far more than its size in the document.
Every resolver call adds the work of its coerced arguments. A call is charged
each time it runs, so a large variable used under many aliases or by every item
of a returned list is charged for every use. A field whose arguments would
exceed the limit is not resolved; it fails with an
`Argument work limit exceeded` field error, and null propagates as for any
other field error. Coercion stops as soon as the limit would be exceeded. Work
done coercing arguments that then fail, whether by exceeding the limit or for
another reason, stays charged, so repeating such a field under aliases cannot
repeat the work without bound. This is an execution error: the maintained
adapters return 294 with
`data` and `errors`. A subscription root field over the limit fails as a
request error before its source is created. Each subscription event starts with
a new budget. The coerced variable values of a request are limited to the same
amount before execution; exceeding it is a request error, and the maintained
adapters return 422 with `errors` and no `data`. Applications can set
`argument_work_limit` with `ExecutionOptions`; requests cannot change it.

Each response may also execute at most 50,000 fields and complete at most
50,000 list items by default. Every field in a selection set counts once for
each object it is executed on, including `__typename` and fields repeated through
aliases, fragment spreads, or list items. Every item of every returned list
counts once, including the items of nested lists. Work is charged before it
starts, so a fragment fan-out or an aliased list stops at the limit instead of
running to completion. When either limit is exceeded, execution stops starting
fields, drops resolvers that are still pending without waiting for them, and
the response is replaced by `data: null` and a single
`Field limit exceeded` or `List item limit exceeded` error. This is an execution error:
the maintained adapters return 294 with `data` and `errors`. Top-level mutation
fields are charged together before the first one runs, so a mutation over the
field limit performs no root field; a later nested selection can still exceed
the limit after earlier mutation fields have run, and those effects are not
rolled back. Each subscription event starts with a new budget. Applications can
set `field_limit` and `list_item_limit` with `ExecutionOptions`; requests cannot
change them.

Schema introspection may generate at most 100,000 values per response by
default. Every introspection field value and list item counts once, including
`__typename` and values repeated under different aliases of `__schema` or
`__type`. The standard full introspection query needs about 280 values for
each object type with ten fields of two arguments, so the default admits
schemas of roughly 350 such types. Generation stops as soon as the limit is exceeded, with
a `Response exceeds the limit of 100000 values` error. This is a GraphQL
request error: the maintained adapters return 422 with `errors` and no `data`.
Applications can set `introspection_node_limit` with `ExecutionOptions`; requests
cannot change it.

Each variable and argument value may nest at most 128 arrays and objects by
default, matching the default recursion limit of `serde_json`. Every array or
object counts one level, including those inside custom scalar values and those
filled in from input object default values, so a schema whose defaults nest
deeply can exceed the limit even when the request sends `{}`. A variable that
exceeds it is rejected before any resolver runs, with a
`value of variable … is nested more than 128 levels deep` error. This is a
GraphQL request error: the maintained adapters return 422 with `errors` and no
`data`. An argument that exceeds it, including a variable placed inside an
argument literal, fails its field with an
`input value is nested more than 128 levels deep` field error, or the request
for a subscription root field. Coercing and converting a value uses call stack
in proportion to its depth, so applications that raise `variable_depth_limit`
with `ExecutionOptions` should also confirm the stack size of the threads that
execute requests; requests cannot change the limit.

The runtime implements subscription execution and cancellation, but the adapters
do not provide SSE framing or the `graphql-transport-ws` protocol. These remain
separate work in [#32](https://github.com/Necrass-Dev/NecrassRs/issues/32) and
[#31](https://github.com/Necrass-Dev/NecrassRs/issues/31). Subscriptions are outside
the released HTTP specification's scope. Recognizing `text/event-stream` during
negotiation does not provide an SSE transport: valid SSE-only requests, including
GET mutations, are rejected with 406, and transport failures retain their status
with an empty body.
See [Subscriptions](/docs/subscriptions/) for the implemented runtime behavior.

## Verification coverage

The [Axum adapter tests](https://github.com/Necrass-Dev/NecrassRs/blob/main/crates/necrassrs-axum/tests/http.rs)
and [Actix adapter tests](https://github.com/Necrass-Dev/NecrassRs/blob/main/crates/necrassrs-actix/tests/http.rs)
cover envelope validation, operation restrictions, content negotiation, request
errors, and execution results. Their 294 cases include queries and mutations,
partial data, root null, absent and weighted Accept headers, and preserved bodies.
The example servers add real HTTP/1.1 GET and POST checks, including root-null
execution errors, successful recovery, body limits, and the URI-overflow case.

Run these checks from the repository root:

```sh
cargo test -p necrassrs-http -p necrassrs-axum -p necrassrs-actix \
  -p axum-server@0.3.0 -p actix-server@0.3.0 --locked
```

Keep observed results and remaining conformance work in issues and pull requests.
Passing these checks does not establish full GraphQL or HTTP conformance.

### External compliance checker

The [graphql-http.com checker](https://graphql-http.com/) provides another view of
the HTTP contract. For reproducible local checks, use the published
[`graphql-http` audits](https://github.com/graphql/graphql-http/blob/v1.23.1/src/audits/server.ts)
with a pinned version. The hosted checker may use a different version.

Start the example servers in separate terminals from the repository root:

```sh
cargo run -p axum-server@0.3.0 --locked
```

```sh
cargo run -p actix-server@0.3.0 --locked
```

With Node.js 22 or later, install the checker outside the workspace and run:

```sh
audit_dir=$(mktemp -d)
npm install --prefix "$audit_dir" --no-save --package-lock=false \
  graphql-http@1.23.1 graphql@16.11.0
node - "$audit_dir" http://127.0.0.1:3000/graphql http://127.0.0.1:3001/graphql <<'JS'
const { auditServer } = require(require.resolve('graphql-http', {
  paths: [process.argv[2]],
}));
(async () => {
  for (const url of process.argv.slice(3)) {
    const results = await auditServer({
      url,
      fetchFn: (url, init) => fetch(url, {
        ...init, signal: AbortSignal.timeout(10000),
      }),
    });
    console.log(JSON.stringify({ url, results: results.map(({ response, ...result }) => ({
      ...result,
      ...(response && {
        httpStatus: response.status,
        contentType: response.headers.get('content-type'),
      }),
    })) }, null, 2));
    if (results.some(result => result.status === 'error')) process.exitCode = 1;
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
JS
```

Preserve the output, repository revision, Node version, and checker version in
the issue or pull request. Inspect every `warn` and `notice`; an exit code of zero
only means the checker reported no `error` results or fatal failures.

Version 1.23.1 predates the September 2026 status contract. Interpret its probes
against their actual requests and the published specification:

- `47DE` expects legacy JSON for `*/*`; NecrassRs prefers GraphQL JSON at equal
  quality. Node's built-in fetch also inserts `Accept: */*` when absent, so `80D8`
  does not test an absent header with this runner. Use the adapter regression
  tests for that case.
- `572B`, `FDE2`, and `7B9B` expect legacy request errors to use 200. NecrassRs
  returns 400 or 422 with the legacy error-labeling rule described above.
- `FDE2` and `74FF` use an invalid field name beginning with a digit, so their
  purported validation probes exercise parsing. `86EE` includes an unused
  variable, which fails validation before coercion; its expected 400 differs
  from the runtime's 422 request-error contract.
- Optional (`MAY`) probes requesting 400 for invalid envelope fields can report
  notices for the adapters' 422 responses. These are not failed requirements.

This checker version does not verify execution-error status 294. Keep the local
query, mutation, partial-data, and root-null regressions as the acceptance checks
for that behavior. It also does not replace deployment-specific limit checks or
provide WebSocket/SSE transport verification.
