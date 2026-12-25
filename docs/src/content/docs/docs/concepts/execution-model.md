---
title: Execution Model
description: How NecrassRs prepares a request, schedules resolvers, reports errors, propagates null, and handles cancellation.
---

NecrassRs executes GraphQL requests against SDL-generated resolver contracts.
The application owns the validated schema, the generated dispatcher, and the
Context value; the runtime borrows them for each request. HTTP adapters only
convert requests and responses around this model; see [HTTP Integration](/docs/http-integration/).

This page describes the current source checkout. Use
[docs.rs](https://docs.rs/necrassrs/) for the API of a published version.

## Request lifecycle

`execute` and `execute_with_options` run a query or mutation in two stages:

1. **Preparation.** Parse the document, validate it against the schema, select
   the operation, and coerce variables.
2. **Execution.** Resolve the selected fields through the dispatcher, then
   complete each result according to its GraphQL type.
   Argument-free scalar and enum fields on non-root Objects complete directly
   from synchronized parent struct fields (plain `T` or `necrassrs::Stored<T>`),
   while resolvers returning composite types receive the immediate child
   selection through `args.selection()`.

The schema is parsed once at startup with `Schema::parse_and_validate`, usually
from `generated::SDL`, and reused across requests. Each request supplies its own
Context, which the runtime passes to resolvers without creating, cloning, or
refreshing it.

Subscriptions use `subscribe` instead. Preparation and source creation happen
once, then execution runs for each source event; see
[Subscriptions](/docs/subscriptions/).

```mermaid
flowchart TD
    accTitle: NecrassRs request and per-field execution pipeline
    accDescr: Requests go through preparation (parse, validate, select operation, coerce variables) before per-field execution. Preparation failures return a request error without data. For each selected field, argument coercion runs first, followed by any SDL-attached InputDirective chain, any SDL-attached FieldDirective chain (INTERFACE, OBJECT, then FIELD_DEFINITION), the field resolver or stored field read, and finally result completion and null propagation.
    Req[GraphQL Request] --> Prep[Preparation<br/>Parse, validate, select operation, coerce variables]
    Prep -->|Invalid| ReqErr[Request Error<br/>errors only, no data]
    Prep -->|Valid| Coerce[Per-field: Argument coercion & defaults]
    Coerce -->|Coercion error| Complete
    Coerce --> InputDir[InputDirective chain<br/>ARGUMENT_DEFINITION -> nested INPUT_FIELD_DEFINITION<br/>only where attached in SDL]
    InputDir -->|Err + extensions.inputPath| Complete
    InputDir -->|Ok| FieldDir[FieldDirective chain<br/>INTERFACE -> OBJECT -> FIELD_DEFINITION<br/>only where attached in SDL]
    FieldDir -->|Short-circuit Err| Complete
    FieldDir -->|next.run| Target[Field Resolver / Stored field read /<br/>Subscription source stream]
    Target -->|Ok or Err| FieldDirOut[Unwind FieldDirective chain<br/>inspect or transform output]
    FieldDirOut --> Complete[Result completion & null propagation]
    Complete --> Resp[GraphQL Response<br/>data + execution errors]
```

Directive chains are generated only at the fields, types, and inputs where a
custom directive is applied in SDL—fields without directives dispatch directly
to their resolver or stored field without middleware overhead. See
[Schema Directives](/docs/directives/) for implementation details.

## Request errors and execution errors

A failure during preparation produces a **request error**: the response contains
`errors` and no `data` entry, and no resolver runs. A failure during execution
produces an **execution error**: the response contains `data`, possibly `null`,
together with `errors` that carry the field's response path and locations.

| Response classification      | Meaning                                                |
| ---------------------------- | ------------------------------------------------------ |
| `is_syntax_error()`          | The document could not be parsed                       |
| `is_request_error()`         | Preparation failed; `data` is absent                   |
| `requires_response_stream()` | A subscription was passed to single-response execution |
| `is_execution_error()`       | Execution produced one or more field errors            |

Resolvers return `ResolverError` for application failures. Its message and
optional extensions become an execution error at that field. Custom
`ARGUMENT_DEFINITION` and `INPUT_FIELD_DEFINITION` directives run after
coercion and before field middleware, attaching `extensions.inputPath` on
rejection. Custom `INTERFACE`, `OBJECT`, and `FIELD_DEFINITION` directives wrap
field resolution from outermost to innermost (interface, then object, then
field, each in SDL order) and may short-circuit with `ResolverError`, which
follows the same path and null-propagation rules; on subscription root fields
they wrap source-stream creation rather than individual events. Argument coercion
failures, result conversion failures, `Stored::Error`, and reading
`Stored::Unselected` for a selected stored field are execution errors at the
same position.
Transports should use these classifications rather than inspecting error text
or whether `data` is null; [GraphQL over HTTP](/docs/graphql-over-http/#status-and-error-contract)
maps them to HTTP statuses.

## Null propagation

When a field fails, its value becomes `null`. If the field's type is non-null,
the `null` propagates to the nearest nullable ancestor field or list item, and
that ancestor becomes `null` instead. If no nullable ancestor exists, the
response's `data` is `null`. The error is reported once, at the field where it
originated.

SDL nullability therefore decides how much of a response survives a failure.
A nullable field isolates its own errors; a non-null field trades that isolation
for a stricter type.

## Scheduling and ordering

| Selection                       | Scheduling                               |
| ------------------------------- | ---------------------------------------- |
| Query root fields               | Polled concurrently                      |
| Fields in nested selection sets | Polled concurrently                      |
| List items                      | Polled concurrently                      |
| Top-level mutation fields       | Awaited one at a time, in document order |

Selections below each mutation field use normal concurrent execution. A mutation
field that propagates `null` to the operation root prevents later top-level
mutation fields from starting.

Concurrency does not change response ordering: Object fields keep query order,
list items keep input order, and errors are merged in the corresponding order.
Applications must not rely on the start or completion order of sibling
resolvers. Execution does not spawn independent tasks or impose a concurrency
limit.

### Batching guarantee

Because sibling fields and list items of one selection are polled concurrently
inside the same request future, their resolvers are all polled for the first
time in the same round. A request-scoped loader stored in `Context` that yields
before dispatching—such as the [`dataloader`](https://crates.io/crates/dataloader)
crate—therefore observes the keys requested by all of them and loads them in a
single batch. See [Batch Loading](/docs/batch-loading/) for the recommended
setup.

This guarantee has two limits:

- **Staggered parents.** Keys requested by parents that complete at different
  times (for example, after different asynchronous work) may be split across
  multiple batches.
- **Top-level mutations.** Top-level mutation fields are awaited one at a time
  in document order, so keys requested in different top-level mutation fields
  are not batched together.

## Cancellation

The future returned by `execute` borrows the schema, dispatcher, request, and
Context, and is `Send`. Dropping it drops in-progress field futures. This does
not roll back external effects that resolvers have already performed, and it
does not stop tasks the application spawned independently.

## Panics and unimplemented resolvers

The runtime does not convert panics into GraphQL errors. Newly generated
resolver stubs call `unimplemented!()`, and applications configure
`panic = "abort"` so that calling one terminates the process instead of
returning a partial response. See
[Build Configuration](/docs/build-configuration/#cargo-setup) for the profile
setup. Return `ResolverError` for every failure that should reach the client.

## Execution options

`ExecutionOptions` holds server-controlled settings passed to
`execute_with_options` or `subscribe_with_options`:

| Field                            | Default  | Effect                                                                                                                                                                                                                                                                                                       |
| -------------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `introspection`                  | `true`   | When `false`, selected `__schema` and `__type` fields are rejected before resolver calls; `__typename` remains available                                                                                                                                                                                     |
| `argument_work_limit`            | 64 MiB   | Fails a field with a field error when its arguments would bring the approximate bytes of argument values passed to resolvers in one response above this limit, and rejects requests whose variable values exceed it; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries) |
| `field_limit`                    | `50000`  | Replaces the response with `data: null` and one error when more fields would execute; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                                                |
| `list_item_limit`                | `50000`  | Replaces the response with `data: null` and one error when more list items would complete; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                                           |
| `introspection_node_limit`       | `100000` | Rejects operations whose introspection would generate more values as request errors; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                                                 |
| `introspection_list_depth_limit` | `2`      | Rejects introspection operations that nest more introspection list fields as request errors; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                                         |
| `variable_depth_limit`           | `128`    | Rejects variable values and fails argument values that nest more arrays and objects, counting input object defaults; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                 |
| `trace_scalars`                  | `false`  | Adds tracing spans for scalar and enum fields; see [Tracing Spans](/docs/tracing-spans/#field-spans)                                                                                                                                                                                                         |
| `validation_work_multiplier`     | `8`      | Rejects documents whose validation work exceeds this multiple of their size, with a 2,048 minimum, as validation errors; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                             |
| `token_limit`                    | `15000`  | Rejects request documents with more lexical tokens as syntax errors; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                                                                                 |
| `request_error_limit`            | `100`    | Returns at most this many errors, the last noting that more were omitted, for documents that fail parsing or validation; see [GraphQL over HTTP](/docs/graphql-over-http/#limitations-and-deployment-boundaries)                                                                                             |

Construct options from `ExecutionOptions::default()` and its setters, such as
`ExecutionOptions::default().token_limit(10_000)`. The struct is non-exhaustive,
so options added by later releases keep their defaults without source changes.
The `necrass init` starter's `src/options.rs` calls every setter with its
default value so that each limit can be reviewed in one place. See
[GraphiQL](/docs/graphiql/) for introspection policy.
