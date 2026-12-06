//! Language, schema, and executable clauses from <https://necrass.rs/docs/reed/#specification-baseline>.
use reed_compiler::{ast, validation::DiagnosticList, ExecutableDocument, Schema};

#[test]
fn language_tokens_and_literal_values() {
    let source = "\u{feff}# ignored\r\nquery Q($s: String = \"\\u0041\\uD83D\\uDE00\", $b: String = \"\"\"\n  first\n    second\n\"\"\") { value }";
    let document = ast::Document::parse(source, "request.graphql").unwrap();
    let ast::Definition::OperationDefinition(operation) = &document.definitions[0] else {
        panic!("expected an operation");
    };
    assert_eq!(
        operation.variables[0]
            .default_value
            .as_ref()
            .unwrap()
            .as_str(),
        Some("A😀")
    );
    assert_eq!(
        operation.variables[1]
            .default_value
            .as_ref()
            .unwrap()
            .as_str(),
        Some("first\n  second")
    );
    for literal in [
        "0",
        "-1",
        "1.25e+2",
        "true",
        "false",
        "null",
        "ACTIVE",
        "[1, null, 2]",
        "{nested: [1]}",
    ] {
        ast::Document::parse(format!("{{ field(value: {literal}) }}"), "request.graphql").unwrap();
    }
    for (source, expected) in [
        (
            "{ field(value: 01) }",
            "syntax error: Numbers must not have non-significant leading zeroes",
        ),
        (
            "{ field(value: 1.) }",
            "syntax error: Unexpected character `)`, expected fractional digit",
        ),
        (
            "{ field(value: 1e) }",
            "syntax error: Unexpected character `)`, expected exponent digit or sign",
        ),
        (
            "{ field(value: 1abc) }",
            "syntax error: Unexpected character `a` as integer suffix",
        ),
        (
            "{ field(value: +1) }",
            "syntax error: Unexpected character \"+\"",
        ),
        (
            r#"{ field(value: "\uD800") }"#,
            "syntax error: invalid unicode escape sequence",
        ),
        (
            r#"{ field(value: "\q") }"#,
            "syntax error: unexpected escaped character",
        ),
        (
            "{ field(value: \"line\nbreak\") }",
            "syntax error: unexpected line terminator",
        ),
        ("{ café }", "syntax error: Unexpected character \"é\""),
        (
            "{ 1field }",
            "syntax error: Unexpected character `f` as integer suffix",
        ),
        (
            "query Q($x: Int = $other) { value }",
            "syntax error: unexpected variable value in a Const context",
        ),
        (
            "{ ...on }",
            "syntax error: expected a Name in Type Condition",
        ),
    ] {
        let errors = ast::Document::parse(source, "request.graphql")
            .expect_err(source)
            .errors;
        assert_reports(source, &errors, expected);
    }
}

#[test]
fn schema_definition_and_extension_clauses() {
    let valid = r#"
        directive @mark repeatable on SCHEMA | SCALAR | OBJECT | INTERFACE | UNION | ENUM | INPUT_OBJECT
        directive @meta on DIRECTIVE_DEFINITION
        directive @feature on FIELD
        extend directive @feature @meta
        schema { query: Query }
        extend schema @mark
        scalar Date
        extend scalar Date @mark
        interface Node { id: ID! }
        extend interface Node { label: String }
        type User implements Node { id: ID! label: String }
        type Query { value(input: Filter): User }
        extend type Query { search: Search }
        union Search = User
        type Other { value: Int }
        extend union Search = Other
        enum Status { ACTIVE }
        extend enum Status { LEGACY }
        input Filter { status: Status }
        extend input Filter { date: Date }
    "#;
    Schema::parse_and_validate(valid, "schema.graphql").unwrap();
    let invalid = [
        ("3.2 unique types", "type Query { value: Int } scalar Query", "the type `Query` is defined multiple times in the schema"),
        ("3.2 reserved names", "type Query { __value: Int }", "a field cannot be named `__value` as names starting with two underscores are reserved"),
        ("3.3 query root required", "type Other { value: Int }", "missing query root operation type in schema definition"),
        ("3.3 object roots", "schema { query: Root } scalar Root", "`Root` field must return an object type"),
        ("3.3 distinct roots", "schema { query: Query mutation: Query } type Query { value: Int }", "the same type `Query` must not be used for multiple root operation types"),
        ("3.3 unique schema", "schema { query: Query } schema { query: Query } type Query { value: Int }", "must not have multiple `schema` definitions"),
        ("3.3.2 duplicate root extension", "type Query { value: Int } schema { query: Query } extend schema { query: Query }", "duplicate definitions for the `query` root operation type"),
        ("3.4 input types", "type Query { value(input: Query): Int }", "`input` field must be of an input type"),
        ("3.4 output types", "input Input { value: Int } type Query { value: Input }", "`value` field must return an output type"),
        ("3.5 scalar extension target", "type Query { value: Int } extend scalar Missing @specifiedBy(url: \"x\")", "type extension for undefined type `Missing`"),
        ("3.6 field uniqueness", "type Query { value: Int value: Int }", "duplicate definitions for the `value` field of object type `Query`"),
        ("3.6 known field types", "type Query { value: Missing }", "cannot find type `Missing` in this document"),
        ("3.6 nonempty object", "type Query", "`Query` has no fields"),
        ("3.6.1 argument uniqueness", "type Query { value(x: Int, x: Int): Int }", "the value `x` is defined multiple times"),
        ("3.6.3 extension kind", "type Query { value: Int } extend interface Query { other: Int }", "adding an interface type extension, but `Query` is an object type"),
        ("3.6.3 duplicate extension field", "type Query { value: Int } extend type Query { value: Int }", "duplicate definitions for the `value` field of object type `Query`"),
        ("3.7 required interface fields", "interface Node { id: ID! } type Query implements Node { value: Int }", "type `Query` does not satisfy interface `Node`: missing field `id`"),
        ("3.7 covariant field type", "interface Node { id: ID! } type Query implements Node { id: String! }", "interface field `Node.id` expects type `ID!` but `Query.id` of type `String!` is not a proper subtype"),
        ("3.7 invariant argument type", "interface Node { value(x: Int): Int } type Query implements Node { value(x: String): Int }", "interface field `Node.value` expects argument `x` of type `Int` but `Query.value` provides type `String`"),
        ("3.7 no additional required argument", "interface Node { value: Int } type Query implements Node { value(x: Int!): Int }", "`Query.value` has extra required argument `x` not present in interface `Node.value`"),
        ("3.7 transitive interfaces", "interface Node { id: ID! } interface Named implements Node { id: ID! } type Query implements Named { id: ID! }", "interface `Query` declares that it implements `Named`, but to do so it must also implement `Node`"),
        ("3.7 no self implementation", "interface Node implements Node { id: ID! } type Query { value: Int }", "interface Node cannot implement itself"),
        ("3.7.1 duplicate interface field extension", "interface Node { id: ID! } extend interface Node { id: ID! } type Query { value: Int }", "duplicate definitions for the `id` field of interface type `Node`"),
        ("3.8 object union members", "union Result = Int type Query { value: Result }", "union member `Int` must be an object type"),
        ("3.8 unique union members", "union Result = Query | Query type Query { value: Int }", "duplicate definitions for the `Query` member of union type `Result`"),
        ("3.8 nonempty union", "union Result type Query { value: Int }", "`Result` has no member types"),
        ("3.8.1 duplicate union extension", "union Result = Query extend union Result = Query type Query { value: Int }", "duplicate definitions for the `Query` member of union type `Result`"),
        ("3.9 unique enum values", "enum Status { ACTIVE ACTIVE } type Query { value: Status }", "duplicate definitions for the `ACTIVE` value of enum type `Status`"),
        ("3.9 reserved enum values", "enum Status { true } type Query { value: Status }", "syntax error: invalid Enum Value"),
        ("3.9 nonempty enum", "enum Status type Query { value: Int }", "`Status` has no enum values"),
        ("3.9.1 duplicate enum extension", "enum Status { ACTIVE } extend enum Status { ACTIVE } type Query { value: Int }", "duplicate definitions for the `ACTIVE` value of enum type `Status`"),
        ("3.10 unique input fields", "input Input { x: Int x: Int } type Query { value: Int }", "duplicate definitions for the `x` field of input object type `Input`"),
        ("3.10 nonempty input", "input Input type Query { value: Int }", "`Input` has no input values"),
        ("3.10.2 duplicate input extension", "input Input { x: Int } extend input Input { x: Int } type Query { value: Int }", "duplicate definitions for the `x` field of input object type `Input`"),
        ("3.13 known directives", "type Query @missing { value: Int }", "cannot find directive `@missing` in this document"),
        ("3.13 directive locations", "type Query @skip(if: true) { value: Int }", "skip directive is not supported for OBJECT location"),
        ("3.13 unique directives", "directive @d on OBJECT type Query @d @d { value: Int }", "non-repeatable directive d can only be used once per location"),
        ("3.13 unique definitions", "directive @d on FIELD directive @d on FIELD type Query { value: Int }", "the directive `@d` is defined multiple times in the schema"),
        ("3.13 directive argument types", "directive @d(x: Query) on FIELD type Query { value: Int }", "`x` field must be of an input type"),
        ("3.13.6 existing directive", "extend directive @missing @deprecated type Query { value: Int }", "directive extension for undefined directive `@missing`"),
        ("3.13.6 duplicate annotation", "directive @d @deprecated on FIELD extend directive @d @deprecated type Query { value: Int }", "non-repeatable directive deprecated can only be used once per location"),
        ("3.13.6 direct cycle", "directive @d on DIRECTIVE_DEFINITION extend directive @d @d type Query { value: Int }", "`d` directive definition cannot reference itself"),
        ("3.13.6 indirect cycle", "directive @a on DIRECTIVE_DEFINITION directive @b @a on DIRECTIVE_DEFINITION extend directive @a @b type Query { value: Int }", "`a` directive definition cannot reference itself"),
        ("3.13.6 cycle through input", "directive @d(x: Input) on INPUT_FIELD_DEFINITION input Input { x: Int @d } type Query { value: Int }", "`d` directive definition cannot reference itself"),
    ];
    for (clause, source, expected) in invalid {
        let errors = Schema::parse_and_validate(source, "schema.graphql")
            .expect_err(clause)
            .errors;
        assert_reports(clause, &errors, expected);
    }
}

const SCHEMA: &str = r#"
    directive @tag(x: Int!) repeatable on FIELD
    enum Status { ACTIVE }
    input Filter { required: Int! optional: Int }
    interface Node { id: ID! }
    type User implements Node { id: ID! }
    type Other { value: Int }
    union Search = User | Other
    type Query {
        value(x: Int, required: Int! = 1, status: Status, filter: Filter): Int
        needs(x: Int!): Int
        user: User
        node: Node
        search: Search
    }
"#;

#[test]
fn executable_validation_clauses() {
    let schema = Schema::parse_and_validate(SCHEMA, "schema.graphql").unwrap();
    for query in [
        "{ value value }",
        "{ a: value(x: 1) b: value(x: 2) }",
        "query Q($x: Int = 1) { needs(x: $x) }",
        "query Q($x: Int) { value(required: $x) }",
        "{ value @tag(x: 1) @tag(x: 2) }",
        "{ node { ... on User { id } } search { ... on User { id } ... on Other { value } } }",
        "query Q($x: Int) { ...F } fragment F on Query { value(x: $x) }",
    ] {
        ExecutableDocument::parse_and_validate(&schema, query, "request.graphql").unwrap();
    }
    let invalid = [
        (
            "5.1.1 executable definitions",
            "type Extra { value: Int } { value }",
            "an executable document must not contain an object type definition",
        ),
        (
            "5.2.1.1 unique operation names",
            "query Q { value } query Q { value }",
            "the operation `Q` is defined multiple times in the document",
        ),
        (
            "5.2.2.1 lone anonymous operation",
            "{ value } query Q { value }",
            "anonymous operation cannot be selected when the document contains other operations",
        ),
        (
            "5.3.1 defined fields",
            "{ Value }",
            "type `Query` does not have a field `Value`",
        ),
        (
            "5.3.1 union field selection",
            "{ search { id } }",
            "type `Search` does not have a field `id`",
        ),
        (
            "5.3.2 field merging",
            "{ a: value a: needs(x: 1) }",
            "cannot select different fields into the same alias `a`",
        ),
        (
            "5.3.2 argument merging",
            "{ value(x: 1) value(x: 2) }",
            "operation must not provide conflicting field arguments for the same name `value`",
        ),
        (
            "5.3.3 leaf selections",
            "{ value {} }",
            "field selection of scalar type `Int` must not have subselections",
        ),
        (
            "5.3.3 composite selections",
            "{ user }",
            "interface, union and object types must have a subselection set",
        ),
        (
            "5.4.1 known arguments",
            "{ value(unknown: 1) }",
            "the argument `unknown` is not supported by `Query.value`",
        ),
        (
            "5.4.2 unique arguments",
            "{ value(x: 1, x: 2) }",
            "the argument `x` is provided multiple times",
        ),
        (
            "5.4.3 required arguments",
            "{ needs }",
            "the required argument `Query.needs(x:)` is not provided",
        ),
        (
            "5.4.3 non-null arguments",
            "{ needs(x: null) }",
            "expected value of type Int!, found null",
        ),
        (
            "5.5.1.1 unique fragments",
            "{ ...F } fragment F on Query { value } fragment F on Query { value }",
            "the fragment `F` is defined multiple times in the document",
        ),
        (
            "5.5.1.2 known fragment type",
            "{ ...F } fragment F on Missing { value }",
            "type condition `Missing` of fragment `F` is not a type defined in the schema",
        ),
        (
            "5.5.1.3 composite fragment type",
            "{ ...F } fragment F on Int { __typename }",
            "fragment `F` must have a composite type in its type condition",
        ),
        (
            "5.5.1.4 used fragments",
            "{ value } fragment F on Query { value }",
            "fragment `F` must be used in an operation",
        ),
        (
            "5.5.2.1 defined spreads",
            "{ ...Missing }",
            "cannot find fragment `Missing` in this document",
        ),
        (
            "5.5.2.2 no fragment cycles",
            "{ ...F } fragment F on Query { ...G } fragment G on Query { ...F }",
            "`F` fragment cannot reference itself",
        ),
        (
            "5.5.2.3 possible spreads",
            "{ user { ... on Other { value } } }",
            "inline fragment with type condition `Other` cannot be applied to `User`",
        ),
        (
            "5.6.1 literal type",
            "{ value(x: \"1\") }",
            "expected value of type Int, found a string",
        ),
        (
            "5.6.1 enum literal kind",
            "{ value(status: \"ACTIVE\") }",
            "expected value of type Status, found a string",
        ),
        (
            "5.6.1 enum membership",
            "{ value(status: MISSING) }",
            "value `MISSING` does not exist on `Status`",
        ),
        (
            "5.6.2 known input fields",
            "{ value(filter: {required: 1, extra: 1}) }",
            "field `extra` does not exist on `Filter`",
        ),
        (
            "5.6.3 unique input fields",
            "{ value(filter: {required: 1, required: 2}) }",
            "the value `required` is defined multiple times",
        ),
        (
            "5.6.4 required input fields",
            "{ value(filter: {}) }",
            "the required field `Filter.required` is not provided",
        ),
        (
            "5.6.4 non-null input fields",
            "{ value(filter: {required: null}) }",
            "expected value of type Int!, found null",
        ),
        (
            "5.7.1 defined directives",
            "{ value @missing }",
            "cannot find directive `@missing` in this document",
        ),
        (
            "5.7.2 directive location",
            "query Q @skip(if: true) { value }",
            "skip directive is not supported for QUERY location",
        ),
        (
            "5.7.3 unique directives",
            "{ value @skip(if: true) @skip(if: false) }",
            "non-repeatable directive skip can only be used once per location",
        ),
        (
            "5.4 directive argument name",
            "{ value @tag(other: 1) }",
            "the argument `other` is not supported by `@tag`",
        ),
        (
            "5.4 directive required argument",
            "{ value @tag }",
            "the required argument `@tag(x:)` is not provided",
        ),
        (
            "5.8.1 unique variables",
            "query Q($x: Int, $x: Int) { value(x: $x) }",
            "the variable `$x` is declared multiple times",
        ),
        (
            "5.8.2 input variables",
            "query Q($x: Query) { value(x: $x) }",
            "`$x` variable must be of an input type",
        ),
        (
            "5.8.3 defined variables in fragments",
            "{ ...F } fragment F on Query { value(x: $x) }",
            "variable `$x` is not defined",
        ),
        (
            "5.8.4 used variables",
            "query Q($x: Int) { value }",
            "unused variable: `$x`",
        ),
        (
            "5.8.5 compatible variables",
            "query Q($x: String) { value(x: $x) }",
            "variable `$x` of type `String` cannot be used where `Int` is expected in `x`",
        ),
        (
            "5.8.5 nullable required variable",
            "query Q($x: Int) { needs(x: $x) }",
            "variable `$x` of type `Int` cannot be used where `Int!` is expected in `x`",
        ),
        (
            "5.8.5 list compatibility",
            "query Q($x: [Int]) { value(x: $x) }",
            "variable `$x` of type `[Int]` cannot be used where `Int` is expected in `x`",
        ),
        (
            "5.6.1 variable default type",
            "query Q($x: Int = \"bad\") { value(x: $x) }",
            "expected value of type Int, found a string",
        ),
    ];
    for (clause, query, expected) in invalid {
        let errors = ExecutableDocument::parse_and_validate(&schema, query, "request.graphql")
            .expect_err(clause)
            .errors;
        assert_reports(clause, &errors, expected);
    }
}

/// Asserts that the clause's own diagnostic is among the reported errors, so a
/// document rejected only for an unrelated reason fails the case.
#[track_caller]
fn assert_reports(case: &str, errors: &DiagnosticList, expected: &str) {
    let messages: Vec<String> = errors
        .iter()
        .map(|diagnostic| diagnostic.to_json().message)
        .collect();
    assert!(
        messages.iter().any(|message| message == expected),
        "{case}: expected {expected:?}, got {messages:?}"
    );
}
