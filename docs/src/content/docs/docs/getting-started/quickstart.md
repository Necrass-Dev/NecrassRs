---
title: Quickstart
description: Install the NecrassRs CLI, create a project, and send your first GraphQL request.
---

## Install the CLI

Install Rust and Cargo using the [official Rust installation guide](https://rust-lang.org/tools/install/).
Use a current stable toolchain. Then install the CLI from crates.io:

```sh
cargo install necrassrs-cli --locked
necrass --version
```

The Cargo package is named `necrassrs-cli`; the installed executable is named
`necrass`. If your shell cannot find it, ensure Cargo's binary directory is on
`PATH` (`~/.cargo/bin` on Unix or `%USERPROFILE%\.cargo\bin` on Windows).

## Create a project

Run the CLI without arguments in a terminal:

```sh
necrass
```

It asks for a project directory, Cargo package name, and backend framework. The
default directory is `my-api`, and the package name defaults to the directory name.
Choose a supported backend framework from the available options.

For scripts or when you already know the settings, use an explicit command:

```sh
necrass init my-api
```

This creates a project without asking questions. Use `--name <NAME>` to override
the Cargo package name and `--framework <FRAMEWORK>` to select a backend framework.

Without a path, `necrass init` uses the current directory. Targets must be new, empty,
or contain only `.git`, so you can run it right after `git init` or in a freshly cloned
empty repository. Existing projects, other nonempty directories, and symbolic-link
targets are rejected.

Use `necrass --help` and `necrass init --help` for command usage. Without a terminal,
supply an explicit command; bare `necrass` prints help and exits with an error.
See the [CLI reference](/docs/cli/) for every argument and the generated files.

The starter uses released NecrassRs packages from crates.io. Cargo records the
resolved package versions in the new project's `Cargo.lock` on the first build.
Keep that lockfile for repeatable builds.

## Run the server and send a request

If you accepted the `my-api` directory or used the commands above:

```sh
cd my-api
cargo run
```

Both starters serve GraphQL on GET and POST `/graphql` and GraphiQL on GET
`/graphiql` at `http://127.0.0.1:3000`. Open
[GraphiQL](http://127.0.0.1:3000/graphiql) and run:

```graphql
{
  hello(name: "Sheri")
}
```

Or send the request from another terminal:

```sh
curl -sS http://127.0.0.1:3000/graphql \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/graphql-response+json' \
  --data '{"query":"{ hello(name: \"Sheri\") }"}'
```

The response is:

```json
{ "data": { "hello": "Hello, Sheri" } }
```

The GraphiQL page is bundled with NecrassRs and works without network access. See
[Introspection and GraphiQL](/docs/graphiql/) for UI and introspection settings.

## From schema to implementation

1. Define your API in `schema/**/*.graphql`.
2. Run `cargo build` to generate contracts and synchronize `src/resolvers.rs`.
3. Implement new resolver bodies and run the server.

Existing fields keep their resolver bodies. New resolver-backed fields receive
`unimplemented!()` stubs, which you must implement before calling them. See
[How It Works](/docs/how-it-works/) for which fields need resolvers, and
[Organizing Resolver Files](/docs/resolver-files/) for what happens when you
rename or delete a field.

After initialization, ordinary builds and runs use Cargo; the CLI is not needed
for schema changes. The starter configures `panic = "abort"` in development and
release builds, so calling an unimplemented resolver terminates the process.
Return `ResolverError` for ordinary application errors. See
[Build Configuration](/docs/build-configuration/) for the generated modules and
build errors, and [Execution Model](/docs/execution-model/) for how requests run.

## Explore the documentation

- Next: [How It Works](/docs/how-it-works/) for the mental model, then the
  [Tutorial](/docs/tutorial/) to build a web server step by step.
- Resolver basics: [Objects & Resolvers](/docs/objects-and-resolvers/),
  [Arguments & Inputs](/docs/arguments-and-inputs/),
  [Context & Errors](/docs/context-and-errors/), and
  [Organizing Resolver Files](/docs/resolver-files/).
- More guides: [Custom Scalars](/docs/custom-scalars/),
  [Schema Directives](/docs/directives/), [Batch Loading](/docs/batch-loading/),
  [Subscriptions](/docs/subscriptions/),
  [HTTP Integration](/docs/http-integration/), and
  [OpenTelemetry](/docs/opentelemetry/).
- Example projects: [Personnel Management System](/docs/personnel-management/)
  for Object, Interface, and Union results, and
  [Subscription Console](/docs/subscription-console/) for subscriptions.
- Reference: [Type Mappings](/docs/type-mappings/),
  [Build Configuration](/docs/build-configuration/), [CLI](/docs/cli/), and
  [GraphQL over HTTP](/docs/graphql-over-http/).
- Concepts: [Execution Model](/docs/execution-model/) and [Reed](/docs/reed/).

These pages follow the source checkout from which this site is built; they do not
describe a versioned release. Use [docs.rs](https://docs.rs/necrassrs/) for the
API reference of a published version.
