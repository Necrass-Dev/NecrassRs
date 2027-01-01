Changelog
=========

Version 0.5.4
-------------

Released on January 1, 2027.

### necrassrs

 -  Added `std::fmt::Debug`, `Response::has_errors()`, and
    `Response::errors()` for inspecting execution and subscription
    responses in tests, plus the Testing guide. [[#168]]

[#168]: https://github.com/Necrass-Dev/NecrassRs/issues/168


Version 0.5.3
-------------

Released on December 27, 2026.

### necrassrs

 -  Added `necrassrs::relay` with Relay Cursor Connections and Global Object
    Identification helpers (`PaginationArgs`, `ValidatedPagination`,
    `Direction`, `Cursor`, `PageInfo`, `Edge`, `Connection`, `GlobalId`, and
    `GlobalIdCodec`), plus the Relay Connections & Global IDs guide. [[#155]]

[#155]: https://github.com/Necrass-Dev/NecrassRs/issues/155

### necrassrs-build

 -  Added `RelayConfig`, `Builder::relay_connection`,
    `Builder::relay_connections`, and `codegen::generate_with_relay` to
    opt conforming Relay `*Connection` types into mapping to
    `necrassrs::relay::Connection<Node>` with build-time shape validation.
    [[#155]]


Version 0.5.2
-------------

Released on December 26, 2026.

### necrassrs

 -  Added `Directive`, `Next`, `FieldDirective`, and `InputDirective` for
    implementing custom GraphQL schema directive middleware on
    `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`, `ARGUMENT_DEFINITION`, and
    `INPUT_FIELD_DEFINITION` locations. [[#100]]
 -  Documented and regression-tested the execution model's concurrent polling
    batching guarantee (and its limits for staggered parents and sequential
    top-level mutations) for request-scoped loaders stored in `Context`, and
    added the Batch Loading guide. [[#154]]

[#100]: https://github.com/Necrass-Dev/NecrassRs/issues/100
[#154]: https://github.com/Necrass-Dev/NecrassRs/issues/154

### necrassrs-build

 -  Added `Builder`, `DirectiveConfig`, `BuildError::Configuration`, and
    `codegen::generate_with_config` to generate custom schema directive
    middleware, synchronize directive stubs, and configure annotation-only or
    codegen-only directives (stripping codegen-only directives from
    `generated::SDL`). [[#100]]

### reed-compiler

 -  Added `Schema::to_sdl_without_directives` to serialize SDL while omitting
    definitions and applications of named directives. [[#100]]
 -  Implemented `std::str::FromStr` for `Name` alongside `TryFrom<&str>`.


Version 0.5.0
-------------

Released on December 23, 2026.

### necrassrs

 -  Added `Stored<T>`, `FieldMarker`, `Selection`, `Clone` on `ResolverError`,
    and child-selection dispatch methods so non-root Object leaf fields can
    resolve from parent struct fields and composite-result resolvers can
    inspect immediate child selections. `Field` now requires `FieldMarker`
    with `PARENT_TYPE` and `NAME` constants; custom `Field` implementations
    must implement `FieldMarker`.  [[#156]]
 -  `ExecutionOptions` is now non-exhaustive and has a setter for every
    field, so later releases can add options without breaking existing code.
    Outside the crate, a struct expression no longer compiles, even one that
    ends in `..Default::default()`, and destructuring needs `..`. Replace
    `ExecutionOptions { introspection: false, ..Default::default() }` with
    `ExecutionOptions::default().introspection(false)`. Fields stay public,
    so reading options is unchanged. The setters are not `const fn`; build
    options in a function or a `std::sync::LazyLock` instead of a `const`
    item. [[#119]]

[#119]: https://github.com/Necrass-Dev/NecrassRs/issues/119
[#156]: https://github.com/Necrass-Dev/NecrassRs/issues/156

### necrassrs-build

 -  Changed code generation and resolver synchronization to resolve
    argument-free scalar and enum fields on non-root Objects from synchronized
    parent struct fields (supporting opt-in `necrassrs::Stored<T>`), expose
    `Args::selection()` on composite-result fields, and emit concrete
    non-generic Interface and Union output enums. When upgrading from 0.4,
    remove application-owned pass-through resolvers named by synchronization,
    populate the generated `crate::resolvers::<Object>` struct fields (moving
    any struct placed in a submodule behind an explicit `pub use`), drop
    generic type arguments from generated Interface and Union output types,
    and add `..` if destructuring composite-result `Args`.  [[#156]]

### necrassrs-cli

 -  Added a `.gitignore` file to projects created by `necrass init` that
    ignores the `target/` build directory, so a new project can be
    committed to Git without extra setup. [[#151]]
 -  The starter's `src/options.rs` now starts from
    `ExecutionOptions::default()` and calls a setter for every option, so it
    keeps compiling when later releases add options. A project created by an
    earlier `necrass init` must rewrite its `src/options.rs` this way when
    upgrading, turning each `field: value,` line into `.field(value)`.
    [[#119]]
 -  `necrass init` now accepts a target directory whose only entry is `.git`,
    so a project can be created right after `git init` or in a freshly cloned
    empty repository. A `.git` symbolic link and any other existing entry are
    still rejected, and the error names the conflicting entry. [[#151]]

[#151]: https://github.com/Necrass-Dev/NecrassRs/issues/151

### reed-compiler

 -  Added a `description: Option<Node<str>>` field to
    `ast::VariableDefinition` (re-exported as
    `executable::VariableDefinition`), populated it during CST conversion,
    and updated the AST printer to emit variable descriptions following the
    block-string and control-character escaping rules.  This is a breaking
    change for code outside the crate that constructs `VariableDefinition`
    with a struct expression or destructures it exhaustively; add
    `description: None` (or `..` in patterns) when upgrading.  [[#124]]
 -  Changed schema coordinate lookup methods in `coordinate` to return
    `Ok(None)` (or `None` for `TypeCoordinate::lookup` and
    `DirectiveCoordinate::lookup`) when the leaf schema element does not
    exist, matching GraphQL September 2026.  `SchemaLookupError` now reports
    a missing non-leaf directive as `MissingDirective`, reports a non-object/
    non-interface type on `FieldArgumentCoordinate::lookup` as `InvalidType`,
    and removes the unreachable `MissingArgument` and
    `InvalidArgumentAttribute` variants.  Update callers of `lookup*` methods
    to handle `Option` and any matches on the removed error variants.  This
    is a breaking change.  [[#139]]
 -  Changed schema validation to reject a field marked `@deprecated` that
    implements an interface field that is not deprecated, as GraphQL
    September 2026 requires.  A schema with `interface I { f: Int }` and
    `type T implements I { f: Int @deprecated }` used to build and now fails.
    Deprecate the interface field as well, or remove `@deprecated` from the
    implementing field.  This is a breaking change.  [[#107]]
 -  Changed schema validation to reject `@oneOf` applied by an input object
    extension, such as `extend input A @oneOf { y: Int }`, which used to make
    `A` a OneOf input object.  Move `@oneOf` to the input object definition;
    an extension may still add fields to it.  This is a breaking change.
    [[#107]]
 -  Changed schema validation to reject `@specifiedBy` on a built-in scalar,
    such as `extend scalar Int @specifiedBy(url: "…")`, which used to expose
    the URL as `specifiedByURL`.  Remove the directive.  Directives that an
    extension applies to a built-in scalar are now validated like those on
    other scalars, so an undefined directive or one that does not allow the
    `SCALAR` location is rejected.  This is a breaking change.  [[#107]]
 -  `validation::ValidationOptions` is now non-exhaustive and has a setter
    for each field, so later releases can add options without breaking
    existing code. Outside the crate, a struct expression no longer compiles,
    even one that ends in `..Default::default()`, and destructuring needs
    `..`. Replace
    `ValidationOptions { work_multiplier: 16, ..Default::default() }` with
    `ValidationOptions::default().work_multiplier(16)`. Fields stay public,
    so reading options is unchanged. The setters are not `const fn`.
    [[#119]]

[#107]: https://github.com/Necrass-Dev/NecrassRs/issues/107
[#124]: https://github.com/Necrass-Dev/NecrassRs/issues/124
[#139]: https://github.com/Necrass-Dev/NecrassRs/issues/139

### reed-parser

 -  Added `cst::VariableDefinition::description()` to access the optional
    `Description` child node parsed on GraphQL variable definitions.
    [[#124]]
 -  Changed the parser to require braces with at least one root operation
    type on a schema definition, and at least one root operation type inside
    braces on a schema extension, as GraphQL September 2026 requires.
    `schema @d` and `extend schema @d { }` are now syntax errors.  Add the
    root operation types to the schema definition, as in
    `schema @d { query: Query }`, or drop the empty braces, as in
    `extend schema @d`.  This is a breaking change.  [[#107]]


Version 0.4.14
--------------

Released on December 12, 2026.

### necrassrs

 -  Fixed a variable definition without a colon, such as `$a Int`, reporting
    `expected a Name` along with follow-on syntax errors. The request now
    fails with a single `expected COLON, got Int` error. [[#132]]
 -  Fixed syntax errors for a line terminator or an invalid escape sequence
    in a string value locating the start of the string instead of the
    offending characters. [[#132]]

[#132]: https://github.com/Necrass-Dev/NecrassRs/issues/132

### reed-compiler

 -  Fixed `OperationMap::get` and `OperationMap::get_mut` reporting an
    ambiguous request when the document contains no operation and no
    operation name is given. They now return `Must provide an operation.`,
    the message graphql-js uses. [[#132]]
 -  Fixed syntax error diagnostics for a line terminator or an invalid escape
    sequence in a string value covering the whole string. The diagnostic now
    covers only the offending characters. [[#132]]

### reed-parser

 -  Fixed a variable definition or an input value definition without a colon,
    such as `$a Int` or `a Int`, reporting `expected a Name` and ending the
    enclosing definition early. It now reports a single
    `expected COLON, got Int` error and parses the type, default value, and
    directives that follow. [[#132]]
 -  Fixed lexer errors inside a string value reporting the start of the
    string instead of the offending characters. `unexpected line terminator`
    now points at the line terminator, and `unexpected escaped character` and
    `invalid unicode escape sequence` point at the escape sequence. When a
    string has several such problems, the first one is reported. `Error::data`
    still holds the whole string token, and the new `Error::range` method
    returns the reported byte range. [[#132]]


Version 0.4.13
--------------

Released on December 11, 2026.

### necrassrs-build

 -  Fixed a line feed in a schema file or directory name injecting Cargo build
    script instructions, such as `cargo::rustc-cfg`, `cargo::rustc-env`, or
    `cargo::rustc-link-arg`, into the consuming package's build. `build` now
    fails with an `InvalidInput` I/O error before emitting any
    `cargo::rerun-if-changed` directive when a discovered schema path, the
    schema directory, or a resolver source path contains a line feed or
    carriage return. Error messages now escape these characters in paths.
    [GHSA-rjpg-79xx-pjh4]
 -  Fixed resolver synchronization dropping restrictive file permissions when
    it moves the custom scalar module to a new path, such as from
    `scalars.rs` to `_scalars.rs` after the schema adds a scalar named
    `scalars`. The new file was created with the process's default mode, so a
    module kept at `0600` could become readable by other local users. The
    moved module now keeps the original file's permissions, and a file
    restored by rollback after a failed synchronization keeps its original
    permissions as well. Staging files are created no more permissive than
    their final mode on Unix.
    [GHSA-76qw-7c6f-rjvh]
 -  Fixed resolver synchronization following a symbolic link in an ancestor
    directory of a nested resolver module. A link such as `src/resolvers/a`
    combined with inline modules like `mod a { mod b { mod c; } }` let `build`
    read and rewrite a Rust file outside the project, because only the
    immediate parent directory and the file itself were checked. Every
    directory between `src/` and a resolver source file must now be a real
    directory, and `build` fails with an `InvalidInput` I/O error before
    reading or writing when any of them is a symbolic link.
    [GHSA-mxj9-rq9j-mw6c]

[GHSA-rjpg-79xx-pjh4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-rjpg-79xx-pjh4
[GHSA-76qw-7c6f-rjvh]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-76qw-7c6f-rjvh
[GHSA-mxj9-rq9j-mw6c]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-mxj9-rq9j-mw6c

### necrassrs-http

 -  Added `graphiql_html()`, which renders the self-contained GraphiQL page
    that the Axum and Actix Web adapters serve. [GHSA-8qwx-wx77-2j85]

[GHSA-8qwx-wx77-2j85]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-8qwx-wx77-2j85

### necrassrs-axum

 -  Fixed the built-in GraphiQL page running JavaScript fetched from esm.sh
    without integrity checks. A changed CDN response, or a new release of an
    editor dependency the page loaded without a pinned version, ran in the
    application's origin with the visitor's authority.
    `necrassrs_axum::graphiql_html()` now returns a self-contained page with
    GraphiQL, its editor workers, styles, and fonts inlined, and a Content
    Security Policy that allows only that inlined script to run. The page no
    longer needs network access beyond the GraphQL endpoint. It is about 7 MB
    before compression, and a Content Security Policy the application adds to
    the UI route must allow inline styles, `blob:` workers, and `data:` fonts.
    [GHSA-8qwx-wx77-2j85]

### necrassrs-actix

 -  Fixed the built-in GraphiQL page running JavaScript fetched from esm.sh
    without integrity checks. A changed CDN response, or a new release of an
    editor dependency the page loaded without a pinned version, ran in the
    application's origin with the visitor's authority.
    `necrassrs_actix::graphiql_html()` now returns a self-contained page with
    GraphiQL, its editor workers, styles, and fonts inlined, and a Content
    Security Policy that allows only that inlined script to run. The page no
    longer needs network access beyond the GraphQL endpoint. It is about 7 MB
    before compression, and a Content Security Policy the application adds to
    the UI route must allow inline styles, `blob:` workers, and `data:` fonts.
    [GHSA-8qwx-wx77-2j85]

### reed-compiler

 -  Fixed `FloatValue` deserialization accepting text with an empty exponent,
    such as `"1e"` or `"1.5E+"`, which made `FloatValue::try_to_f64`,
    `Value::to_f64`, and validation of `Float` arguments panic in debug builds.
    Deserialization now rejects such text, and `try_to_f64` returns
    `FloatOverflowError` for any text that does not parse as `f64` instead of
    asserting.
    [GHSA-7xc2-5q76-27p2]
 -  Fixed schema validation taking time exponential in the schema size when
    input objects or directive definitions reference shared types along many
    paths without forming a cycle. A few dozen input objects whose fields
    reference the next one twice, or directives whose arguments use a scalar
    that applies the previous directive, could keep
    `Schema::parse_and_validate` busy for minutes, and far longer with more
    references per type. Input object cycles are now decided once per schema,
    and directive cycle checks enter each referenced type and directive once.
    The depth limit for input objects now measures the shallowest finite value,
    so a `@oneOf` input object is measured through its shallowest alternative.
    [GHSA-p5c9-r4vx-wfj7]

[GHSA-7xc2-5q76-27p2]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-7xc2-5q76-27p2
[GHSA-p5c9-r4vx-wfj7]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-p5c9-r4vx-wfj7

### reed-parser

 -  Fixed `Parser::parse_type` panicking instead of returning a syntax tree
    with errors when the input does not start with a type, such as an empty
    string, leading whitespace, a non-type token, or a lexer error before the
    first token, and when the token limit stops lexing before the first token.
    The returned tree now reports the syntax error and has a `NamedType` root
    without a name. `reed_compiler::Parser::parse_type` and
    `reed_compiler::schema::Type::parse` now return these errors as
    diagnostics instead of panicking.
    [GHSA-q238-m36q-g6cc]

[GHSA-q238-m36q-g6cc]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-q238-m36q-g6cc


Version 0.4.12
--------------

Released on December 6, 2026.

### necrassrs

 -  Fixed `@include(if: $variable)` including the field when the variable's
    value is null. A null value is not `true`, so the field is now excluded,
    as GraphQL September 2026 requires; `@skip(if: $variable)` with a null
    value still keeps the field. A null reaches execution only when a
    request sends `null` for a variable that has a default value, such as
    `$show: Boolean = true`, so responses to those requests change.
    [[#106]]
 -  Fixed a `Float` argument reaching the resolver as a double next to the
    written number, whether it was a literal or a variable; for example,
    `9007199254740991.0` arrived as `9007199254740990.0`. Float inputs now
    round to the nearest double. This enables the `serde_json`
    `float_roundtrip` feature, which Cargo feature unification applies to
    every use of `serde_json` in the application; `serde_json` documents it as
    roughly twice as slow at parsing floats. [[#121]]
 -  Fixed an empty subscription operation, such as `subscription { }`, passing
    validation. It is now a validation error (HTTP 422 in the adapters);
    single-response execution used to report it as a subscription that
    requires a response stream (406), and `subscribe` rejected it only after
    validation. [[#106]]
 -  Fixed requests that pass `null` to `includeDeprecated` on
    `__Type.enumValues`, `__Type.inputFields`, `__Field.args`, or
    `__Directive.args`. Validation now rejects them, as it already did for
    `__Type.fields` and `__Schema.directives`, and introspection reports
    these arguments as `Boolean!`. [[#106]]
 -  Fixed responses for an execution error under `__schema`. The error now
    propagates through the non-null `__schema` field and makes the response
    `data` null, as GraphQL September 2026 requires; the `__schema` key used
    to be dropped while the sibling fields were returned. The other root
    fields are no longer resolved in that case. [[#106]]
 -  Added `Request::with_mutations_allowed` and
    `Response::is_mutation_not_allowed`. A request that disallows mutations is
    parsed and validated as usual, and a selected mutation is then rejected
    with a request error before variables are coerced or a resolver runs.
    HTTP adapters disallow mutations for GET requests. [[#98]]
 -  Deprecated `Request::operation_type`. It parses the document again with
    the default parser settings instead of the `ExecutionOptions` used for
    execution, so its answer can differ from what execution selects. Use
    `Request::with_mutations_allowed` to keep a request from executing a
    mutation. [[#98]]
 -  Fixed `Float` variables rejecting integers from 9007199254740991
    (2^53 − 1) upward. Any integer now rounds to the nearest double, as
    `Float` literals already did, and only a value that overflows to
    infinity is rejected. [[#106], [#122]]
 -  Fixed requests failing with a syntax error when a comma followed an
    alias name, a `...` spread, an operation description, or `extend`, or
    when a variable definition had a description. These requests now
    parse as GraphQL September 2026 requires; a variable description has
    no effect on execution. [[#106]]

[#98]: https://github.com/Necrass-Dev/NecrassRs/issues/98
[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
[#121]: https://github.com/Necrass-Dev/NecrassRs/issues/121
[#122]: https://github.com/Necrass-Dev/NecrassRs/issues/122

### necrassrs-axum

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

### necrassrs-actix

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

### reed-compiler

 -  Changed `coerce_variable_values` to accept any integer for a `Float`
    variable and round it to the nearest double. Integers from
    9007199254740991 (2^53 − 1) upward, including `i64::MAX`, were
    rejected. Only a value that overflows to infinity is rejected now.
    [[#106], [#122]]
 -  Changed how strings are printed. Quoted strings now escape U+007F to
    U+009F like U+0000 to U+001F, and a description that contains a control
    character other than a line feed or tab is printed as an escaped quoted
    string instead of a block string, which printed the character raw. GraphQL
    September 2026 recommends escape sequences for both ranges. [[#120]]
 -  Fixed `Float` input coercion producing a double next to the written
    number, for variables and for literals; for example,
    `9007199254740991.0` became `9007199254740990.0`. reed-compiler now
    enables the `serde_json` `float_roundtrip` feature, which Cargo feature
    unification applies to every use of `serde_json` in the build; `serde_json`
    documents it as roughly twice as slow at parsing floats. [[#121]]
 -  Fixed documents that place a comma after an alias name, a `...` spread,
    a definition description, or `extend`, or that describe a variable
    definition, failing to parse. A variable description is accepted but
    not kept: `ast::VariableDefinition` has no field for it yet, so printing
    the document drops it. [[#106], [#124]]
 -  Fixed introspection execution including a field under
    `@include(if: $variable)` when the variable's value is null. The field
    is now excluded, as GraphQL September 2026 requires, and
    `@skip(if: $variable)` with a null value still keeps it. [[#106]]
 -  Fixed the `includeDeprecated` argument of `__Type.enumValues`,
    `__Type.inputFields`, `__Field.args`, and `__Directive.args`, which was a
    nullable `Boolean`. All six `includeDeprecated` arguments are now
    `Boolean! = false` as GraphQL September 2026 specifies, so validation
    rejects an explicit `null` and introspection reports the argument as
    non-null. [[#106]]
 -  Fixed validation of a subscription operation that selects no root field,
    such as `subscription { }` or a subscription whose only selection is an
    empty fragment. GraphQL September 2026 requires exactly one root field;
    validation now reports that the subscription must select exactly one root
    field, unless building the document already reported an error. [[#106]]

[#120]: https://github.com/Necrass-Dev/NecrassRs/issues/120
[#124]: https://github.com/Necrass-Dev/NecrassRs/issues/124

### reed-parser

 -  Added parsing of a description before a variable definition, such as
    `query Q("d" $x: Int)`, as GraphQL September 2026 allows. The
    description is a `DESCRIPTION` child of the `VARIABLE_DEFINITION` node.
    [[#106]]
 -  Fixed a comma after an alias name, a `...` spread, a definition
    description, or `extend` causing a syntax error. Commas are now ignored
    wherever whitespace is, as GraphQL September 2026 requires. [[#106]]


Version 0.4.11
--------------

Released on December 4, 2026.

### necrassrs

 -  Fixed a request occupying an async worker and a large amount of memory
    during validation when it spread a fragment under many parent fields.
    With default `ExecutionOptions` and on any schema with introspection
    enabled, a valid request of about 64 KB that spread a 3,700-field
    fragment under 800 parents took about 200 ms and 220 MB of memory, and
    concurrent requests multiplied the memory. Such a request now fails as a
    request error with the validation work limit message within a few
    milliseconds. Applications whose documents spread a large fragment under
    many parent fields that also select fields of their own, or select one
    response name many times on an interface and on many of its object
    types, may need a larger `validation_work_multiplier`; for example, a
    document that spreads a 50-field fragment under 50 parents that each
    select `id` exceeds the default of 8. [GHSA-g289-j9xw-mvmg]
 -  Fixed a request spending time quadratic in its document size during
    validation. A request of about 35 KB that selected one field twice with
    wide object arguments in a fragment spread under many parents occupied an
    async worker for about half a second before it was rejected, with default
    `ExecutionOptions` and on any schema. Validation now takes time
    proportional to the arguments, and `validation_work_multiplier` also
    bounds the argument comparisons of fields that share a response name.
    A request that selected one field twice with list arguments of different
    lengths, such as `{ f(a: [1]) f(a: [1, 2]) }`, was executed with only
    one of the argument values; it now fails as a request error.
    [GHSA-mggw-r98c-gpjh]
 -  Fixed a small request exhausting memory, CPU, or the call stack through
    input object default values. A missing input object field is filled from
    its default value, and that default may omit fields with defaults of their
    own, so against a schema with branching or long default chains an argument
    such as `{}`, an omitted argument with a default, or a `{}` variable
    expanded into gigabytes of values or deep enough nesting to abort the
    process. Argument and variable coercion now stops as soon as a value
    exceeds `ExecutionOptions::argument_work_limit` or
    `ExecutionOptions::variable_depth_limit`. Both limits now apply to the
    coerced values, including fields filled in from defaults: the depth limit
    also covers argument values, including a variable placed inside an
    argument literal, and the work limit also bounds the coerced variable
    values of a request, which fail as a request error. Work done coercing
    arguments that then fail stays charged, so aliases cannot repeat
    abandoned work. [GHSA-pcw7-6hm5-vf8f]
 -  Changed argument work to approximate the bytes of coerced argument
    values. Each null, scalar, or enum now costs 256, each list or input
    object 320, each input object field 32 more, and each string its length
    in bytes; previously every value counted once. The default
    `ExecutionOptions::argument_work_limit` is now 64 MiB instead of
    4,000,000. Applications that set the limit explicitly, including projects
    generated by `necrass init`, should review the value: the old default
    now admits about 15,000 scalar values per response.
    [GHSA-pcw7-6hm5-vf8f]
 -  Fixed requests with wide input objects spending time quadratic in the
    object width before any resolver runs. Coercing an input object literal
    argument, and checking an input object variable against its literal form,
    scanned the supplied object once per schema field, so a 2 MiB variable
    list of wide objects could take hundreds of milliseconds. Both steps now
    index the supplied fields and take linear time. Coerced argument values
    are unchanged. [GHSA-cwjw-cc92-2qwf]

[GHSA-g289-j9xw-mvmg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-g289-j9xw-mvmg
[GHSA-mggw-r98c-gpjh]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-mggw-r98c-gpjh
[GHSA-pcw7-6hm5-vf8f]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-pcw7-6hm5-vf8f
[GHSA-cwjw-cc92-2qwf]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cwjw-cc92-2qwf

### necrassrs-cli

 -  Changed the `argument_work_limit` written by `necrass init` to 64 MiB, the
    new default, because argument work now approximates bytes instead of
    counting values. [GHSA-pcw7-6hm5-vf8f]

### reed-compiler

 -  Fixed field-merging validation spending time and memory proportional to
    the number of parent fields times the size of a fragment spread under
    them. The fragment was expanded again for every parent, and every
    expansion was kept until validation ended, so a valid document of about
    80 KB that spread a 3,000-field fragment under 3,000 parents, each
    selecting one field of its own, took about half a second and 600 MB of
    memory to validate. Parents that select only the same fragment spreads
    now share one expansion of the fragment. Validation against a schema
    also counts the selections that field merging visits, and the copies of
    fields selected on an interface or union that join the fields of each
    object type selecting the same response name, against the validation
    work limit of `ValidationOptions`, together with its argument
    comparisons. A document that spreads a large fragment under many parents
    that select fields of their own, or that selects one response name many
    times on an interface and on many of its object types, now fails
    validation with the work limit error; for example, selecting `x` 45
    times on an interface and once on each of 45 implementing types exceeds
    the default limit. Such documents may need a larger `work_multiplier`.
    [GHSA-g289-j9xw-mvmg]
 -  Fixed result coercion errors exposing the value a resolver returned. When
    a resolver returned a value that did not fit a field's enum or built-in
    scalar type, the field error message included the whole value, so a
    resolver mistakenly returning an internal record for an `ID` field sent
    that record to the client. These messages now name only the expected type
    and the kind of the returned value, such as "resolver returned an object,
    expected ID". A string outside an enum now reads "resolver returned a
    string that is not a value of enum `T`", and an out-of-range integer
    reads "resolver returned an integer which overflows Int".
    [GHSA-cv3q-6wcv-f94f]
 -  Fixed validation spending time quadratic in the document size when
    checking that fields can merge. A fragment spread under many parents
    repeated the comparison of its fields' arguments, and the hashing of its
    fields, once for each parent, so a document of about 35 KB with wide
    object arguments spent about half a second of CPU in validation, even
    when its arguments were not defined by the schema. Each pair of fields
    with arguments is now compared once. Validation against a schema also
    counts these argument comparisons against the validation work limit of
    `ValidationOptions`, separately from the existing count, so a document
    whose many distinct field pairs repeat large arguments fails validation
    with the work limit error. A conflict between fields with arguments in a
    fragment spread under several parents is now reported once instead of
    once per parent. [GHSA-mggw-r98c-gpjh]
 -  Fixed field merging treating list argument values of different lengths
    as equal when the shorter list matched the beginning of the longer one.
    A document such as `{ f(a: [1]) f(a: [1, 2]) }` passed validation; it now
    fails with a conflicting field arguments error. [GHSA-mggw-r98c-gpjh]
 -  Fixed validation spending time quadratic in the size of an input object
    literal. Checking a literal against its input object type, and comparing
    object arguments of fields merged under the same response name, scanned
    the whole object once per field, so a wide object literal took tens of
    milliseconds at the default token limit and grew quadratically as the
    limit was raised. Validation now indexes object fields and takes linear
    time. Validation results and diagnostics are unchanged.
    [GHSA-cwjw-cc92-2qwf]
 -  Fixed variable coercion building unbounded values from input object
    default values. A missing input object field is filled from its default
    value, recursively, so a `{}` variable for a type with branching or long
    default chains could expand into gigabytes of values or nest deep enough to
    exhaust the call stack. Added `request::VariableCoercionLimits` and
    `request::coerce_variable_values_with_limits()` to bound the depth and the
    work of coerced values; work approximates the bytes the values occupy.
    `coerce_variable_values()` and
    `coerce_variable_values_with_depth_limit()` now apply a default work
    limit of 64 MiB, and the depth limit now also counts nesting filled in from
    default values. Coercion stops with a request error as soon as a limit is
    exceeded. [GHSA-pcw7-6hm5-vf8f]

[GHSA-cv3q-6wcv-f94f]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cv3q-6wcv-f94f


Version 0.4.10
--------------

Released on December 1, 2026.

### necrassrs

 -  Fixed a resolver receiving an argument value of the wrong shape. A
    variable used inside an input object field or a list item was checked
    only by its named type, so a request such as
    `query($x: [Int]) { inp(v: {req: $x}) }` against an `Int!` field
    passed `{"req": [1, 2]}` to the resolver. Such requests now fail as
    request errors before any resolver runs. A request that used a nullable
    variable for a non-null input object field without a default value, and
    previously failed only when the variable was null, is now rejected even
    when the variable is set. [GHSA-gh8w-x2cx-wjx9]

[GHSA-gh8w-x2cx-wjx9]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-gh8w-x2cx-wjx9

### reed-compiler

 -  Fixed validation accepting a variable whose type does not fit where it is
    used inside an input object field, a list item, or a directive argument.
    Only the named type was compared there, so a document passing a `[Int]`
    variable to an `Int!` input object field, or a nullable variable to a
    non-null input object field without a default value, was valid and its
    value reached execution unchanged. These positions now follow the same
    variable usage rule as arguments, so such documents fail validation; a
    nullable variable may still be used where the enclosing input object field
    declares a default value. A variable whose default value is `null` no
    longer counts as having a default value when it is used in a non-null
    position. The diagnostic for a disallowed variable now reads "cannot be
    used where `T` is expected in `name`", naming the enclosing argument or
    input object field for a list item; its GraphQL.js-compatible JSON message
    is unchanged. [GHSA-gh8w-x2cx-wjx9]


Version 0.4.9
-------------

Released on November 30, 2026.

### necrassrs

 -  Fixed a deeply nested variable overflowing the stack and aborting the
    process. Variable coercion had no depth bound, so an application passing
    a variable nested tens of thousands of levels with
    `Request::with_variables` crashed. The new
    `ExecutionOptions::variable_depth_limit` bounds how many arrays and
    objects a variable value may nest, including inside custom scalar values,
    with a default of 128; a deeper value fails as a request error before any
    resolver runs. The maintained adapters cannot parse a deeper variable, so
    the default rejects no HTTP request. Existing exhaustive
    `ExecutionOptions` struct literals must add the field or use
    `..Default::default()`. [GHSA-cqjm-xhf9-q2m4]
 -  Fixed a small invalid request producing an error response many times its
    size. Each undefined field in a document added its own error, so a
    request of about 15 kilobytes repeating one unknown field returned about
    7,500 errors, and nesting the repetition deep in a recursive type made
    validating one such request use close to 100 megabytes of memory. The new
    `ExecutionOptions::request_error_limit`, with a default of 100, bounds the
    errors collected and returned for a document that fails parsing or
    validation; once it is reached, further errors are discarded and the last
    error is `too many errors; additional errors were omitted`. An error for
    an exceeded token, recursion, or validation-work limit is kept in place of
    other errors. Status codes are unchanged. Clients that relied on receiving
    every error of a document with more than 100 now receive only 99 of them
    until the application raises the limit. Existing exhaustive
    `ExecutionOptions` struct literals must add this field or use
    `..Default::default()`. [GHSA-2q5f-w9jv-ghvg]

[GHSA-cqjm-xhf9-q2m4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cqjm-xhf9-q2m4
[GHSA-2q5f-w9jv-ghvg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-2q5f-w9jv-ghvg

### necrassrs-cli

 -  The starter's `src/options.rs` now lists
    `ExecutionOptions::variable_depth_limit`. Projects created by an earlier
    version must add `variable_depth_limit: 128` to their `src/options.rs`
    when upgrading. [GHSA-cqjm-xhf9-q2m4]
 -  The starter's `src/options.rs` now sets
    `ExecutionOptions::request_error_limit` to its default of 100.
    Starters created by earlier versions fail to compile against this
    release until the field is added. [GHSA-2q5f-w9jv-ghvg]

### reed-compiler

 -  Added `ValidationOptions::diagnostic_limit` and
    `Parser::diagnostic_limit`, which bound the diagnostics reported for one
    document. Excess diagnostics are discarded as they are found and the last
    reported diagnostic says that further errors were omitted; diagnostics
    for exceeded parser or validation limits are kept in place of other
    diagnostics. Validation with `ValidationOptions`, including
    `ExecutableDocument::parse_and_validate` and `validate`, now applies
    `validation::DEFAULT_DIAGNOSTIC_LIMIT`, 100 diagnostics, by default;
    previously every diagnostic was kept, so a document repeating an unknown
    field produced one diagnostic per repetition. `Parser` applies no limit
    unless one is set. Existing exhaustive `ValidationOptions` struct
    literals must add this field or use `..Default::default()`.
    [GHSA-2q5f-w9jv-ghvg]
 -  Fixed `request::coerce_variable_values` overflowing the stack on a deeply
    nested variable. It now rejects a variable value that nests more than
    `request::DEFAULT_VARIABLE_DEPTH_LIMIT`, 128, arrays and objects with a
    request error before coercion. The new
    `request::coerce_variable_values_with_depth_limit` takes another limit.
    `Execution` with raw variable values applies the default limit as well.
    [GHSA-cqjm-xhf9-q2m4]
 -  Fixed variable coercion copying an input object's whole subtree again at
    every level of a recursive input type. A variable that nested a large list
    about 120 input objects deep could make a 2 MB request use more than 8 GB
    of memory before execution started; each supplied value is now coerced
    once, so coercion work grows linearly with the variable's size. Coerced
    objects keep the supplied key order with defaults appended, as before.
    [GHSA-6qq4-4fc2-69v4]

[GHSA-6qq4-4fc2-69v4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-6qq4-4fc2-69v4


Version 0.4.8
-------------

Released on November 28, 2026.

### necrassrs

 -  Fixed `ExecutionOptions::argument_work_limit` counting a string argument
    as one value regardless of its length, so one large string variable
    passed under many aliases was copied for every alias without reaching the
    limit. Each string now also counts its length in bytes, and the default
    limit is raised from 1,000,000 to 4,000,000 so that a string argument as
    large as the default HTTP body limit still fits. Requests that pass many
    long strings to resolvers may now reach the limit. [GHSA-gc4x-f785-hfm2]
 -  Fixed a small request making execution do unbounded work. Fragment
    spreads that double the selected fields at every level, aliases repeating a
    long returned list, aliased `__typename` under list items, and aliases of
    `__schema` could each make a request of a few kilobytes execute millions
    of fields or use more than a gigabyte of memory. The new
    `ExecutionOptions::field_limit` and `ExecutionOptions::list_item_limit`
    bound the fields executed and the list items completed in one response,
    each with a default of 50,000; work is charged before it starts, and a
    response over either limit drops resolvers that are still pending and is
    replaced by `data: null` and a single error.
    Top-level mutation fields are charged together, so a mutation over the
    field limit performs no root field. The new
    `ExecutionOptions::introspection_node_limit` bounds the values schema
    introspection generates, with a default of 100,000, and an operation over
    it fails as a request error. Each subscription event has its own budget.
    GraphQL requests cannot override these server settings. Responses that
    legitimately exceed a default, such as 5,000 list items with ten fields
    each, now fail until the application raises the limit. Existing
    exhaustive `ExecutionOptions` struct literals must add these fields or
    use `..Default::default()`. [GHSA-gc4x-f785-hfm2]

[GHSA-gc4x-f785-hfm2]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-gc4x-f785-hfm2

### necrassrs-cli

 -  The starter's `src/options.rs` now lists every `ExecutionOptions` field
    with its default value instead of `..Default::default()`, so each
    execution limit can be adjusted in place. Upgrading NecrassRs with a new
    option makes the file fail to compile until the new field is added.

### reed-compiler

 -  Added `Execution::response_node_limit`, which bounds the values completed
    for one response, and `introspection::partial_execute_with_node_limit`.
    Each field value and list item counts once, and execution stops as soon as
    the limit is exceeded with a request error instead of a partial response.
    Both `Execution` and `introspection::partial_execute` now apply
    `resolvers::DEFAULT_RESPONSE_NODE_LIMIT`, 100,000 values, by default;
    previously the response size was unbounded, so aliases of `__schema`
    could generate gigabytes of introspection data. Callers that need larger
    responses must set a higher limit. [GHSA-gc4x-f785-hfm2]


Version 0.4.7
-------------

Released on November 25, 2026.

### necrassrs

 -  Fixed request validation and field argument coercion work growing
    quadratically with the number of fields that pass operation variables as
    arguments. Responses and errors are unchanged. [GHSA-hq2r-87c2-972j]
 -  Fixed resolver argument work multiplying with aliases and returned list
    items. A large variable or list literal used by many aliases, or by a
    field selected under every item of a long returned list, was copied for
    every resolver call, so a small request could keep the server busy for
    seconds. Fields under a returned list now share one coerced argument map,
    and the new `ExecutionOptions::argument_work_limit` bounds the argument
    values passed to resolvers in one response, with a default of 1,000,000.
    A field over the limit fails with a field error and null propagates as for
    other field errors; each subscription event has its own budget. GraphQL
    requests cannot override this server setting. Existing exhaustive
    `ExecutionOptions` struct literals must add this field or use
    `..Default::default()`. [GHSA-9gx9-5rq5-8523]

[GHSA-hq2r-87c2-972j]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-hq2r-87c2-972j
[GHSA-9gx9-5rq5-8523]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-9gx9-5rq5-8523

### reed-compiler

 -  Fixed executable-document validation work growing quadratically with the
    number of variable references, such as many aliased fields, repeated
    arguments, or list items that use operation variables. Validation results
    and diagnostics are unchanged. [GHSA-hq2r-87c2-972j]


Version 0.4.6
-------------

Released on November 22, 2026.

### necrassrs

 -  Upgraded the `tracing` feature's OpenTelemetry dependencies from
    `opentelemetry` 0.31 and `tracing-opentelemetry` 0.32 to
    `opentelemetry` 0.33 and `tracing-opentelemetry` 0.34. This is a breaking
    change for applications that enable the `tracing` feature: their
    `opentelemetry`, `opentelemetry_sdk`, exporter, and
    `tracing-opentelemetry` dependencies must move to the same versions, or
    span names and OpenTelemetry context from NecrassRs will not reach their
    tracer provider. `opentelemetry_sdk` 0.33 also fixes GHSA-w9wp-h8wv-79jx,
    which affects 0.32.0 and earlier.

### necrassrs-actix

 -  Changed the `actix-web` dependency to require 4.19 or later and to disable
    its default features. `necrassrs-actix` no longer enables Actix Web's
    HTTP/2, compression, cookie, WebSocket, or macro features on the
    application's behalf, so applications that disable them no longer pull in
    `h2` 0.3, `brotli`, or `zstd`. An application that uses one of these
    features must enable it on its own `actix-web` dependency; applications
    that declare `actix-web = "4"` keep the defaults. Run
    `cargo update -p actix-web -p actix-http` to pick up the fixed Actix Web
    and Actix HTTP releases for RUSTSEC-2026-0446, RUSTSEC-2026-0447,
    RUSTSEC-2026-0448, RUSTSEC-2026-0455, RUSTSEC-2026-0552,
    RUSTSEC-2026-0553, and RUSTSEC-2026-0554; `actix-http` 3.21.3 or later
    includes every fix. [[#101]]

[#101]: https://github.com/Necrass-Dev/NecrassRs/issues/101

### necrassrs-cli

 -  Changed the Actix Web project created by `necrass init --framework actix`
    to depend on `actix-web` 4.19 or later with default features disabled and
    only the `macros` feature enabled. New projects no longer resolve Actix Web
    and Actix HTTP releases affected by recent advisories, and no longer pull in
    `h2` 0.3, which is affected by RUSTSEC-2026-0258, or `brotli` and `zstd`.
    Enable features such as `http2` or the `compress-*` features on the
    project's `actix-web` dependency when the application needs them.
    [[#101]]


Version 0.4.5
-------------

Released on November 22, 2026.

### necrassrs

 -  Fixed introspection requests bypassing the introspection list depth limit
    by reusing a named fragment deeper than its first use, which let a small
    request produce exponentially large introspection responses. Such requests
    now fail as request errors before introspection runs, and the maintained
    adapters return 422. Added
    `ExecutionOptions::introspection_list_depth_limit` so applications can
    change the limit; the default of 2 keeps the previous limit. GraphQL
    requests cannot override this server setting. Existing exhaustive
    `ExecutionOptions` struct literals must add this field or use
    `..Default::default()`.

### reed-compiler

 -  Fixed `introspection::check_max_depth` accepting operations that nest more
    introspection list fields than its limit when a named fragment is reused
    deeper than its first use or inside another fragment, including reuse
    primed by spreads skipped with `@skip`. Reused fragments now count toward
    the same limit as fragments traversed for the first time. Added
    `introspection::check_max_depth_with_limit` and
    `introspection::DEFAULT_MAX_LIST_DEPTH` so callers can choose how many
    nested `fields`, `inputFields`, `interfaces`, and `possibleTypes` lists
    an operation may select.


Version 0.4.4
-------------

Released on November 19, 2026.

### necrassrs

 -  Fixed a request within the default token limit aborting the server
    process by overflowing the stack of a Tokio worker thread during
    validation, even with introspection disabled. Requests whose composed
    selection depth exceeds 500 now fail as validation errors with a single
    `too much recursion` error, and the maintained adapters return 422.

### reed-compiler

 -  Fixed executable validation overflowing the thread stack when fragment
    spreads compose a deeply nested selection. Validation now rejects any
    operation or fragment, including unused fragments, whose selection depth
    exceeds 500, reporting a single `too much recursion` error and skipping
    the rest of validation. A definition's own selection set has depth 1, and
    each nested selection set entered through a field, an inline fragment, or
    a fragment spread adds one level. Such documents no longer report other
    diagnostics alongside the recursion error.


Version 0.4.3
-------------

Released on November 17, 2026.

### necrassrs

 -  Added `ExecutionOptions::token_limit` so applications can change the
    request parser token limit. GraphQL requests cannot override this server
    setting. Existing exhaustive `ExecutionOptions` struct literals must add
    this field or use `..Default::default()`.
 -  Fixed malformed GraphQL documents producing one syntax error per invalid
    character, which let a small request allocate and return a very large
    error response. Request parsing now stops after 15,000 lexical tokens by
    default, matching Apollo Router's `parser_max_tokens`. Whitespace, commas,
    comments, and invalid characters count as tokens, and documents over the
    limit are rejected as syntax errors.


Version 0.4.2
-------------

Released on November 16, 2026.

### necrassrs

 -  Added `ExecutionOptions::validation_work_multiplier` so applications can
    choose the relative executable-validation limit. The default is 8; a value
    of zero applies only the fixed 2,048-work minimum. GraphQL requests cannot
    override this server setting. Existing exhaustive `ExecutionOptions` struct
    literals must add this field or use `..Default::default()`.

### necrassrs-cli

 -  Added editable `src/options.rs` to new Axum and Actix projects. Both
    generated handlers use its `ExecutionOptions` for request validation and
    execution. Existing projects can adopt the same `execute_with_options` call.

### reed-compiler

 -  Fixed excessive executable-document validation work when multiple operations
    reuse shared fragments. Documents that exceed the validation work limit now
    return a validation error; applications may need to reduce repeated work in
    such documents. Applications can set the relative work multiplier through
    `ValidationOptions`; its default remains 8.


Version 0.4.1
-------------

Released on November 15, 2026.

### reed-parser

 -  Fixed excessive CPU use when parsing GraphQL string literals with malformed
    braced Unicode escapes. Valid Unicode escapes retain their existing
    behavior. [GHSA-frqr-7pr4-8x92]

[GHSA-frqr-7pr4-8x92]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-frqr-7pr4-8x92


Version 0.4.0
-------------

Released on November 13, 2026.

### necrassrs

 -  Added `Response::is_execution_error` to distinguish completed execution
    results containing errors from request errors. [[#93]]

[#93]: https://github.com/Necrass-Dev/NecrassRs/issues/93

### necrassrs-axum

 -  Changed completed execution results containing errors to return HTTP `294`,
    while preserving the negotiated JSON response body. [[#93]]

### necrassrs-actix

 -  Changed completed execution results containing errors to return HTTP `294`,
    while preserving the negotiated JSON response body. [[#93]]


Version 0.3.0
-------------

Released on November 13, 2026.

### necrassrs

 -  Added optional OpenTelemetry integration through the `tracing` Cargo feature
    and an application-configured `tracing-opentelemetry` subscriber layer.
    [[#91]]
     -  Added GraphQL operation spans with operation type and name, plus
        separate parsing, validation, variable-coercion, and execution spans to
        locate request bottlenecks. Custom scalar validation and introspection
        are included in their respective phases.
     -  Added Object, Interface, and Union field spans by default, with
        concrete schema coordinates and dot-separated response paths containing
        aliases and list indices. Set `ExecutionOptions::trace_scalars` to
        `true` to include scalar and enum fields; introspection fields remain
        excluded. Field duration includes arguments, the resolver, and
        descendant completion.
     -  Added operation error status for request failures, partial GraphQL
        errors, and null propagation, origin error events without propagation
        duplicates, and `necrassrs.cancelled=true` for cancelled operations.
        Framework telemetry excludes raw documents, input and response values,
        error messages and extensions, authentication headers, and application
        Context values.
     -  Added subscription lifetime and per-event processing spans, including
        event errors, terminal source errors, and cleanup on cancellation.
        Completed event spans can be exported before the overall subscription
        ends.
     -  Added an OpenTelemetry manual and Axum and Actix Web examples with HTTP
        parent spans, parent-based sampling, stdout export, and provider
        shutdown. Applications retain ownership of telemetry configuration and
        distributed context propagation.
 -  Changed `ExecutionOptions` to include `trace_scalars: bool`, defaulting to
    `false`. This breaks exhaustive struct literals even without the `tracing`
    feature. Replace `ExecutionOptions { introspection: false }` with
    `ExecutionOptions { introspection: false, ..Default::default() }`, or supply
    `trace_scalars` explicitly. This change follows the minor-version policy for
    0.x releases. [[#91]]

[#91]: https://github.com/Necrass-Dev/NecrassRs/issues/91

### necrassrs-cli

 -  Added prebuilt `necrass` CLI archives to GitHub Releases for Linux x86\_64,
    macOS Intel and Apple Silicon, and Windows x86\_64. Verify downloads using
    the SHA-256 digests provided by GitHub. [[#89]]

[#89]: https://github.com/Necrass-Dev/NecrassRs/issues/89


Version 0.2.1
-------------

Released on November 10, 2026.

### necrassrs

 -  Added `necrassrs::Request::operation_type(&self) -> Option<OperationType>`,
    which exposes the unambiguously selected operation type; schema validation
    still happens during execution.  [[#30]]
 -  Changed valid subscriptions sent to single-response execution to reject
    the request without creating a source. HTTP adapters return 406 for this
    rejection; execution errors continue to use 200.
    `necrassrs::Response::requires_response_stream(&self) -> bool` identifies
    this subscription rejection.  [[#30]]

### necrassrs-http

 -  Added
    `necrassrs_http::response_media_types<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<ResponseMediaTypes>`
    with `json: Option<&'static str>`, `legacy_json: bool`, and
    `event_stream: bool` fields, plus the `EVENT_STREAM` media-type constant.  [[#30]]

### necrassrs-axum

 -  Added support for GET queries, URL-encoded variables, and operation
    selection. Enable GET on the existing GraphQL handler alongside POST.
    Mutations over GET return 405 without executing resolvers. POST now
    requires an object envelope, validates `extensions`, and still ignores
    unknown properties. The `GraphQLRequest` extractor's
    `FromRequest::Rejection` changed from
    `axum::extract::rejection::JsonRejection` to `axum::response::Response`;
    update custom code that names or matches that associated type.  [[#30]]
 -  Fixed negotiated JSON media types on HTTP errors when clients accept both
    JSON response formats. GraphQL request errors for legacy JSON-only clients
    still use `application/graphql-response+json`. Method errors take priority
    over response negotiation; SSE-only transport errors keep their error
    status and send an empty body. Axum's native oversized-URI parser returns
    414 before application dispatch. This change does not implement SSE event
    delivery or WebSocket transport.  [[#30]]
 -  Moved GraphiQL to `/graphiql` in the maintained Axum and tutorial examples.
    `/graphql` now serves GET and POST GraphQL requests. Applications should
    expose `graphiql_html("/graphql")` on its own GET route and enable GET on
    their GraphQL handler. The UI remains opt-in, and its endpoint argument
    continues to identify the API route.  [[#30]]

### necrassrs-actix

 -  Added GET query support with URL-encoded variables and operation selection.
    Mount existing GraphQL handlers on both GET and POST to enable GET requests.
    GET mutations return 405 before resolver execution. POST requests now
    require an object envelope and validate the `extensions` field while
    continuing to ignore unknown properties.  [[#30]]
 -  Fixed HTTP error responses to preserve the negotiated JSON media type for
    clients accepting both JSON response formats. Legacy JSON-only clients
    continue to receive `application/graphql-response+json` for GraphQL request
    errors. Method failures take precedence over response negotiation. SSE-only
    transport failures retain their error status with an empty body. Native
    oversized-URI parser errors remain framework-owned: Actix returns 400
    before application dispatch. SSE event delivery and WebSocket transport
    are not implemented by this change.  [[#30]]
 -  Moved GraphiQL to `/graphiql` in the maintained Actix example, leaving
    `/graphql` for GET and POST GraphQL requests. Existing applications should
    register `graphiql_html("/graphql")` on a separate GET route and register
    their GraphQL handler for GET as well as POST. GraphiQL remains opt-in and
    its endpoint argument still points to the API route.  [[#30]]

### necrassrs-cli

 -  Moved GraphiQL to `/graphiql` in the CLI starters, leaving `/graphql` for
    GET and POST GraphQL requests. Open `/graphiql` to use the UI.  [[#30]]

[#30]: https://github.com/Necrass-Dev/NecrassRs/issues/30


Version 0.2.0
-------------

Released on November 5, 2026.

### necrassrs

 -  Changed NecrassRs releases to use one shared version tag and one set of
    product-level release notes for all eight public packages. This release
    changes release coordination only; applications upgrading from 0.1.2 do
    not require source changes.  [[#86]]

[#86]: https://github.com/Necrass-Dev/NecrassRs/issues/86


Version 0.1.2
-------------

Released on November 4, 2026.

### necrassrs

 -  Added GraphQL subscription execution, including source streams and response
    delivery.
 -  Fixed validation of merged subscription root selections and their response
    keys.

### necrassrs-build

 -  Added generated subscriber contracts and resolver source synchronization
    for GraphQL subscriptions.
 -  Made generated enum values cloneable so owned values can be delivered by
    subscription streams.


Version 0.1.1
-------------

Released on November 2, 2026.

### necrassrs

 -  Documented the public NecrassRs package boundaries and removed obsolete
    Apollo migration records.

### reed-compiler

 -  Documented the public Reed Compiler package boundary.

### reed-parser

 -  Documented the public Reed Parser package boundary.


Version 0.1.0
-------------

Initial release.  Released on November 2, 2026.

### necrassrs

 -  Added SDL-first GraphQL query and mutation execution with custom scalar
    support, composite results, input coercion, error propagation, and
    concurrent query fields.

### necrassrs-build

 -  Added generated Rust contracts and editable resolver synchronization.

### necrassrs-http

 -  Added shared GraphQL-over-HTTP negotiation for the Axum and Actix Web
    adapters.

### necrassrs-axum

 -  Added the Axum adapter with GraphQL-over-HTTP negotiation, request context
    isolation, introspection, and GraphiQL support.

### necrassrs-actix

 -  Added the Actix Web adapter with GraphQL-over-HTTP negotiation, request
    context isolation, introspection, and GraphiQL support.

### necrassrs-cli

 -  Added the `necrass` initializer with Axum and Actix Web project templates.

### reed-compiler

 -  Added the Reed GraphQL compiler package used by NecrassRs.

### reed-parser

 -  Added the Reed GraphQL parser package used by NecrassRs.
