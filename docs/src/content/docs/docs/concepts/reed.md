---
title: Reed
description: GraphQL parsing, models, validation, and introspection for Rust.
---

Reed is the GraphQL compiler toolkit in this workspace. NecrassRs uses Reed to
parse and validate schemas and operations, but both Reed packages are also
available for direct use in GraphQL tools and applications.

## Reed Parser

[`reed-parser`](https://crates.io/crates/reed-parser) provides lexical analysis,
error-resilient parsing, and typed concrete syntax trees for GraphQL schemas and
executable documents. Use it when a tool needs direct access to GraphQL syntax,
tokens, or source structure.

- [API documentation on docs.rs](https://docs.rs/reed-parser/)
- [Package README and examples](https://github.com/Necrass-Dev/NecrassRs/tree/main/crates/reed-parser)

## Reed Compiler

[`reed-compiler`](https://crates.io/crates/reed-compiler) builds on Reed Parser
with schema and executable-document models, validation, diagnostics,
introspection, and input coercion. Use it when an application needs validated
GraphQL semantics rather than direct concrete-syntax-tree access.

- [API documentation on docs.rs](https://docs.rs/reed-compiler/)
- [Package README and examples](https://github.com/Necrass-Dev/NecrassRs/tree/main/crates/reed-compiler)

NecrassRs re-exports the public Reed types used by its runtime contracts, so an
ordinary NecrassRs application does not need to add a direct Reed dependency.

## Specification baseline

Reed targets [GraphQL September 2026](https://spec.graphql.org/September2026/).
No runtime edition switch is provided, and the baseline is not a claim of
complete conformance. Future versions may adopt a newer baseline; updates need
an explicit comparison, regression checks, and compatibility notes.

The [conformance tests](https://github.com/Necrass-Dev/NecrassRs/blob/main/crates/reed-compiler/tests/conformance.rs)
and [clause checks](https://github.com/Necrass-Dev/NecrassRs/blob/main/crates/reed-compiler/tests/clause_inventory.rs)
check the compiler against this baseline. [Issue #18](https://github.com/Necrass-Dev/NecrassRs/issues/18)
tracks integrated conformance work. HTTP and streaming transport behavior is a
separate contract documented in [HTTP Integration](/docs/http-integration/).

In two rules, the prose and the formal algorithm of the September 2026 text give
different answers. In
[Fragment Spread Is Possible](https://spec.graphql.org/September2026/#sec-Fragment-Spread-Is-Possible),
the prose says an interface type fragment "can always be spread into an
interface scope which it implements", while the formal algorithm requires a
possible type common to both. In
[All Variable Usages Are Allowed](https://spec.graphql.org/September2026/#sec-All-Variable-Usages-Are-Allowed),
the prose says "Variables used for OneOf Input Object fields must be
non-nullable.", while the formal algorithm allows a nullable variable with a
non-null default value. Reed follows the stricter reading in both, the formal
algorithm in the first and the prose in the second. The graphql-js v17.1.0 source
makes the same choices. Accepting more documents later would not be a breaking
change.
