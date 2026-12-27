---
title: Build Configuration
description: Cargo setup, schema discovery, generated modules, source synchronization, and build errors of necrassrs-build.
---

`necrassrs-build` validates SDL, generates Rust contracts, and synchronizes
resolver source during the Cargo build. Projects created by the
[CLI](/docs/cli/) include this setup.

This page describes the current source checkout. Use
[docs.rs](https://docs.rs/necrassrs-build/) for the API of a published version.

## Cargo setup

| Location                             | Entry                                                |
| ------------------------------------ | ---------------------------------------------------- |
| `[dependencies]`                     | `necrassrs` and the chosen HTTP adapter              |
| `[build-dependencies]`               | `necrassrs-build`                                    |
| `[profile.dev]`, `[profile.release]` | `panic = "abort"` in the application's root manifest |

The abort profiles make a call to an unimplemented resolver terminate the
process. They affect all panics, so return `ResolverError` for ordinary
application failures. Library Cargo profiles do not propagate to applications.

Call `build` from `build.rs` with the schema directory:

```rust title="build.rs"
fn main() -> Result<(), necrassrs_build::BuildError> {
    necrassrs_build::build("schema")
}
```

To configure annotation-only or codegen-only custom directives, use `Builder`:

```rust title="build.rs"
fn main() -> Result<(), necrassrs_build::BuildError> {
    necrassrs_build::Builder::new("schema")
        .annotation_directive("tag")
        .codegen_directive("batch")
        .relay_connection("UserConnection")
        .build()
}
```

`relay_connection` and `relay_connections` opt conforming Relay `*Connection`
Object types into mapping to `necrassrs::relay::Connection<Node>`. Unlisted
types ending in `Connection` keep ordinary struct generation. See
[Relay Connections & Global IDs](/docs/relay/) for shape requirements.

The CLI's `build.rs` also renders `BuildError::Codegen` as a source-annotated
report and exits with status 1.

Include the generated output in `src/generated.rs`, and declare `mod generated;`
and `mod resolvers;` in the application root:

```rust title="src/generated.rs"
include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
```

## Schema discovery

`build(schema_dir)` reads every file with the `.graphql` extension under
`schema_dir`, recursively and sorted by path. Symbolic-link entries, including
linked directories, are skipped. A relative `schema_dir` is resolved against the
package root.

The build emits `cargo::rerun-if-changed` directives for the schema directory
and each discovered file. Because Cargo reads build script output one line at a
time, the build fails before emitting any directive when one of these paths, or
a resolver source path, contains a line feed or carriage return. The schema must
define a Query root.

## Outputs

| Path                   | Ownership                                                                |
| ---------------------- | ------------------------------------------------------------------------ |
| `OUT_DIR/necrassrs.rs` | Disposable; regenerated on every build                                   |
| `src/resolvers.rs`     | Synchronized with SDL; created when absent and written only when changed |

Resolver declarations in modules reachable from `src/resolvers.rs` are also
synchronized, custom scalar declarations are written to
`src/resolvers/scalars.rs`, and runtime directive implementations are written
to `src/resolvers/directives.rs`. See
[Organizing Resolver Files](/docs/resolver-files/) for module discovery and
source ownership, [Custom Scalars](/docs/custom-scalars/) for scalar
regeneration, and [Schema Directives](/docs/directives/) for directive
middleware.

## Generated modules

| Item                    | Contents                                                                   |
| ----------------------- | -------------------------------------------------------------------------- |
| `generated::SDL`        | The validated schema as SDL, for `Schema::parse_and_validate` at startup   |
| `generated::types`      | Enums, input objects, concrete abstract result enums, and resolver `Args`  |
| `generated::fields`     | `FieldMarker` (and `Field` for resolver-backed fields) marker types        |
| `generated::directives` | `Directive` marker types and constant `args` structs (when present)        |
| `generated::resolvers`  | Root resolver marker traits, such as `QueryResolver<Context>`              |
| `generated::dispatch`   | `SchemaDispatcher` (and `Directives` when present), routing field dispatch |

`SchemaDispatcher::new` takes the Query, Mutation, and Subscription root values
in that order, omitting roots absent from the SDL, followed by `Directives`
when the schema applies runtime directives. `generated::SDL` omits configured
codegen-only directives. See [Type Mappings](/docs/type-mappings/) for the Rust type of each
GraphQL type.

## Errors

`build` returns `BuildError`:

| Variant          | Cause                                                                  |
| ---------------- | ---------------------------------------------------------------------- |
| `Environment`    | `OUT_DIR` or `CARGO_MANIFEST_DIR` is missing or not Unicode            |
| `Io`             | A filesystem operation failed, including a rejected source destination |
| `Schema`         | SDL parsing or validation diagnostics                                  |
| `Codegen`        | A valid schema uses a feature that generation does not support         |
| `Configuration`  | Invalid `Builder` directive configuration                              |
| `ResolverSource` | Resolver source could not be parsed or reconciled with the SDL         |

Invalid SDL and generation errors leave resolver source untouched. Generated
output is written before resolver synchronization, so a later error does not
imply that no files changed. Writes are not atomic; an interrupted write may
leave partial output. See
[Recover from synchronization errors](/docs/resolver-files/#recover-from-synchronization-errors)
for resolver source failures.
