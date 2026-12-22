//! Type system validation rules from <https://spec.graphql.org/September2026/#sec-Type-System>.
//!
//! Each source is appended to `type Query { a: Int }`, so its first line is line 2.
use reed_compiler::Schema;

fn diagnostics(sdl: &str) -> Vec<String> {
    let source = format!("type Query {{ a: Int }}\n{sdl}");
    match Schema::parse_and_validate(source, "schema.graphql") {
        Ok(_) => Vec::new(),
        Err(invalid) => invalid
            .errors
            .iter()
            .map(|diagnostic| {
                let error = diagnostic.to_json();
                let location = error
                    .locations
                    .first()
                    .map(|at| format!("{}:{}", at.line, at.column))
                    .unwrap_or_default();
                format!("{location} {}", error.message)
            })
            .collect(),
    }
}

#[track_caller]
fn assert_valid(sdl: &str) {
    assert_eq!(diagnostics(sdl), Vec::<String>::new(), "{sdl}");
}

/// Asserts the complete list of diagnostics.
#[track_caller]
fn assert_errors(sdl: &str, expected: &[&str]) {
    assert_eq!(diagnostics(sdl), expected, "{sdl}");
}

/// Asserts one diagnostic among those produced by syntax error recovery.
#[track_caller]
fn assert_has_error(sdl: &str, expected: &str) {
    let actual = diagnostics(sdl);
    assert!(
        actual.iter().any(|diagnostic| diagnostic == expected),
        "{sdl}: expected {expected:?} in {actual:#?}"
    );
}

/// The mutation and subscription root operation types must be Object types.
#[test]
fn mutation_and_subscription_roots_must_be_object_types() {
    assert_errors(
        "schema { query: Query mutation: M } interface M { a: Int }",
        &["2:33 `M` field must return an object type"],
    );
    assert_errors(
        "schema { query: Query mutation: E } enum E { A }",
        &["2:33 `E` field must return an object type"],
    );
    assert_errors(
        "schema { query: Query subscription: U } type A { a: Int } union U = A",
        &["2:37 `U` field must return an object type"],
    );
    assert_errors(
        "schema { query: Query subscription: S } scalar S",
        &["2:37 `S` field must return an object type"],
    );
    assert_errors(
        "schema { query: Query subscription: In } input In { a: Int }",
        &["2:37 `In` field must return an object type"],
    );
    assert_valid(
        "schema { query: Query mutation: M subscription: S } type M { a: Int } type S { a: Int }",
    );
}

/// A name repeated inside one extension is a duplicate even when the original definition does not declare it.
#[test]
fn duplicates_within_a_single_extension_are_rejected() {
    assert_errors(
        "interface I { a: Int } extend interface I { b: Int b: Int }",
        &["2:52 duplicate definitions for the `b` field of interface type `I`"],
    );
    assert_errors(
        "type A { a: Int } type B { a: Int } union U = A extend union U = B | B",
        &["2:70 duplicate definitions for the `B` member of union type `U`"],
    );
    assert_errors(
        "enum E { A } extend enum E { B B }",
        &["2:32 duplicate definitions for the `B` value of enum type `E`"],
    );
    assert_errors(
        "input In { a: Int } extend input In { b: Int b: Int }",
        &["2:46 duplicate definitions for the `b` field of input object type `In`"],
    );
    assert_valid("interface I { a: Int } extend interface I { b: Int c: Int }");
    assert_valid(
        "type A { a: Int } type B { a: Int } type C { a: Int } union U = A extend union U = B | C",
    );
    assert_valid("enum E { A } extend enum E { B C }");
    assert_valid("input In { a: Int } extend input In { b: Int c: Int }");
}

/// An argument of an interface field must accept an input type.
#[test]
fn interface_field_arguments_must_be_input_types() {
    assert_errors(
        "interface I { f(a: Query): Int }",
        &["2:17 `a` field must be of an input type"],
    );
    assert_errors(
        "type O { a: Int } interface I { f(a: [O!]): Int }",
        &["2:35 `a` field must be of an input type"],
    );
    assert_valid(
        "input In { a: Int } enum E { A } interface I { f(a: Int, b: In, c: [E!]!): Int }",
    );
}

/// DirectiveLocations may start with `|`; an unknown location name is a syntax error.
#[test]
fn directive_locations_allow_a_leading_pipe_and_reject_unknown_names() {
    assert_valid("directive @d on | FIELD | QUERY");
    assert_has_error(
        "directive @d on FIELD | FOO",
        "2:25 syntax error: expected valid Directive Location",
    );
    assert_has_error(
        "directive @d on field",
        "2:17 syntax error: expected valid Directive Location",
    );
}

/// `extend scalar` and `extend directive` require at least one directive.
#[test]
fn scalar_and_directive_extensions_must_add_something() {
    assert_errors(
        "scalar S\nextend scalar S",
        &["3:16 syntax error: expected Directives"],
    );
    assert_errors(
        "directive @d on FIELD\nextend directive @d",
        &["3:20 syntax error: expected Directives"],
    );
    assert_valid("directive @x on SCALAR scalar S extend scalar S @x");
    assert_valid(
        "directive @x on DIRECTIVE_DEFINITION directive @d on FIELD extend directive @d @x",
    );
}

/// A directive applied by `extend directive` must allow the `DIRECTIVE_DEFINITION` location.
#[test]
fn directives_applied_by_a_directive_extension_need_the_directive_definition_location() {
    assert_errors(
        "directive @x on FIELD directive @d on FIELD extend directive @d @x",
        &["2:65 x directive is not supported for DIRECTIVE_DEFINITION location"],
    );
    assert_valid(
        "directive @x on DIRECTIVE_DEFINITION directive @d on FIELD extend directive @d @x",
    );
}

/// A type system document must not contain a fragment definition.
#[test]
fn fragment_definitions_in_a_schema_document_are_rejected() {
    assert_errors(
        "fragment F on Query { a }",
        &["2:1 a schema document must not contain a fragment definition"],
    );
}

/// Built-in scalar names are taken, so a non-scalar type with that name is a duplicate type.
#[test]
fn non_scalar_types_named_like_built_in_scalars_are_rejected() {
    assert_errors(
        "type Int { a: Int }",
        &["2:6 the type `Int` is defined multiple times in the schema"],
    );
    assert_errors(
        "enum String { A }",
        &["2:6 the type `String` is defined multiple times in the schema"],
    );
    assert_errors(
        "input Boolean { a: Int }",
        &["2:7 the type `Boolean` is defined multiple times in the schema"],
    );
    assert_errors(
        "interface ID { a: Int }",
        &["2:11 the type `ID` is defined multiple times in the schema"],
    );
    assert_errors(
        "type A { a: Int } union Float = A",
        &["2:25 the type `Float` is defined multiple times in the schema"],
    );
}

/// `extend scalar` must name a scalar type.
#[test]
fn scalar_extensions_must_name_a_scalar() {
    assert_errors(
        "directive @x on SCALAR type O { a: Int } extend scalar O @x",
        &["2:56 adding a scalar type extension, but `O` is an object type"],
    );
    assert_errors(
        "directive @x on SCALAR enum E { A } extend scalar E @x",
        &["2:51 adding a scalar type extension, but `E` is an enum type"],
    );
}

/// An object field may narrow a union to one of its members, but not to a non-member or to another union.
#[test]
fn implementation_field_types_must_be_valid_union_subtypes() {
    assert_errors(
        "type A { a: Int } type B { a: Int } type C { a: Int } union U = A | B interface I { f: U } type T implements I { f: C }",
        &["2:114 interface field `I.f` expects type `U` but `T.f` of type `C` is not a proper subtype"],
    );
    assert_errors(
        "type A { a: Int } type B { a: Int } union U = A | B union V = A interface I { f: U } type T implements I { f: V }",
        &["2:108 interface field `I.f` expects type `U` but `T.f` of type `V` is not a proper subtype"],
    );
    assert_valid("type A { a: Int } type B { a: Int } union U = A | B interface I { f: U } type T implements I { f: A } type T2 implements I { f: U }");
}

/// An object extension that adds an interface must provide the interface's fields.
#[test]
fn object_extensions_adding_an_interface_must_provide_its_fields() {
    assert_errors(
        "interface I { a: Int } type T { b: Int } extend type T implements I",
        &["2:24 type `T` does not satisfy interface `I`: missing field `a`"],
    );
    assert_valid("interface I { a: Int } type T { b: Int } extend type T implements I { a: Int }");
}

/// A field added by an interface extension must also be provided by implementing interfaces.
#[test]
fn interface_extensions_apply_to_implementing_interfaces() {
    assert_errors(
        "interface I { a: Int } interface J implements I { a: Int } extend interface I { b: Int }",
        &["2:24 type `J` does not satisfy interface `I`: missing field `b`"],
    );
    assert_valid("interface I { a: Int } interface J implements I { a: Int b: Int } extend interface I { b: Int }");
}

/// Reserved `__` names apply to interface types, union types, interface fields, and their arguments.
#[test]
fn interface_and_union_names_must_not_start_with_two_underscores() {
    assert_errors(
        "interface __I { a: Int }",
        &["2:11 an interface type cannot be named `__I` as names starting with two underscores are reserved"],
    );
    assert_errors(
        "type A { a: Int } union __U = A",
        &["2:25 a union type cannot be named `__U` as names starting with two underscores are reserved"],
    );
    assert_errors(
        "interface I { __a: Int }",
        &["2:15 a field cannot be named `__a` as names starting with two underscores are reserved"],
    );
    assert_errors(
        "interface I { a(__x: Int): Int }",
        &["2:17 an argument cannot be named `__x` as names starting with two underscores are reserved"],
    );
}

/// Union members in a definition or an extension must be object types.
#[test]
fn union_members_must_be_object_types() {
    assert_errors(
        "type A { a: Int } union V = A union U = A | V",
        &["2:45 union member `V` must be an object type"],
    );
    assert_errors(
        "type A { a: Int } enum E { X } union U = A | E",
        &["2:46 union member `E` must be an object type"],
    );
    assert_errors(
        "type A { a: Int } input In { a: Int } union U = A | In",
        &["2:53 union member `In` must be an object type"],
    );
    assert_errors(
        "type A { a: Int } interface I { a: Int } union U = A extend union U = I",
        &["2:71 union member `I` must be an object type"],
    );
    assert_errors(
        "type A { a: Int } union V = A union U = A extend union U = V",
        &["2:60 union member `V` must be an object type"],
    );
    assert_valid("type A { a: Int } type B { a: Int } union U = A extend union U = B");
}

/// EnumValue excludes `true`, `false`, and `null`.
#[test]
fn enum_values_must_not_be_true_false_or_null() {
    assert_errors(
        "enum E { true }",
        &["2:10 syntax error: invalid Enum Value"],
    );
    assert_errors(
        "enum E { false }",
        &["2:10 syntax error: invalid Enum Value"],
    );
    assert_errors(
        "enum E { null }",
        &["2:10 syntax error: invalid Enum Value"],
    );
    assert_valid("enum E { TRUE False nil }");
}

/// OneOf rules apply to fields added by an input object extension.
#[test]
fn one_of_fields_added_by_an_extension_must_be_nullable_without_default() {
    assert_errors(
        "input O @oneOf { a: Int } extend input O { b: Int! }",
        &["2:47 OneOf input field `O.b` must be nullable"],
    );
    assert_errors(
        "input O @oneOf { a: Int } extend input O { b: Int = 1 }",
        &["2:53 OneOf input field `O.b` must not define a default value"],
    );
    assert_valid("input O @oneOf { a: Int } extend input O { b: Int }");
}

/// `@specifiedBy` has a required `url` argument.
#[test]
fn specified_by_requires_a_url() {
    assert_errors(
        "scalar S @specifiedBy",
        &["2:10 the required argument `@specifiedBy(url:)` is not provided"],
    );
    assert_valid("scalar S @specifiedBy(url: \"https://example.com/s\")");
}

/// Argument definitions must not be empty, output fields have no default values, and input fields have no arguments.
#[test]
fn field_definition_syntax_errors() {
    assert_errors(
        "type O { a(): Int }",
        &["2:12 syntax error: expected an Argument Definition"],
    );
    assert_errors(
        "interface I { a(): Int }",
        &["2:17 syntax error: expected an Argument Definition"],
    );
    assert_has_error(
        "type O { a: Int = 1 }",
        "2:17 syntax error: expected R_CURLY, got =",
    );
    assert_has_error(
        "input In { a(x: Int): Int }",
        "2:13 syntax error: expected R_CURLY, got (",
    );
}

/// Directives come before `repeatable`, and `on` is required.
#[test]
fn directive_definition_syntax_errors() {
    assert_has_error(
        "directive @x on DIRECTIVE_DEFINITION directive @d repeatable @x on FIELD",
        "2:62 syntax error: expected Directive Locations",
    );
    assert_errors(
        "directive @d FIELD",
        &["2:14 syntax error: expected Directive Locations"],
    );
    assert_errors(
        "directive @d repeatable FIELD",
        &["2:25 syntax error: expected Directive Locations"],
    );
    assert_valid("directive @x on DIRECTIVE_DEFINITION directive @d @x repeatable on FIELD");
}

/// `extend directive` cannot add arguments, locations, or `repeatable`.
#[test]
fn directive_extensions_only_add_directives() {
    assert_has_error(
        "directive @d on FIELD extend directive @d(a: Int)",
        "2:42 syntax error: expected Directives",
    );
    assert_has_error(
        "directive @d on FIELD extend directive @d on QUERY",
        "2:43 syntax error: expected Directives",
    );
    assert_has_error(
        "directive @d on FIELD extend directive @d repeatable",
        "2:43 syntax error: expected Directives",
    );
}

/// `schema { }` has no root operation type, and `extend schema` needs directives or root operation types.
#[test]
fn schema_definition_and_extension_must_not_be_empty() {
    assert_has_error(
        "schema { }",
        "2:10 syntax error: expected Root Operation Type Definition",
    );
    assert_errors(
        "extend schema",
        &["2:14 syntax error: expected directives or Root Operation Type Definition"],
    );
    assert_errors(
        "extend schema\ntype M { a: Int }",
        &["3:1 syntax error: expected directives or Root Operation Type Definition"],
    );
    assert_valid("directive @d on SCHEMA extend schema @d");
}

/// A field that implements an interface field may be deprecated only if the interface field is deprecated.
#[test]
fn deprecated_implementation_fields_need_a_deprecated_interface_field() {
    assert_errors(
        "interface I { f: Int } type T implements I { f: Int @deprecated }",
        &["2:53 `T.f` must not be deprecated because the interface field `I.f` is not deprecated"],
    );
    assert_errors(
        "interface I { f: Int } interface J implements I { f: Int @deprecated } type T implements I & J { f: Int @deprecated }",
        &[
            "2:58 `J.f` must not be deprecated because the interface field `I.f` is not deprecated",
            "2:105 `T.f` must not be deprecated because the interface field `I.f` is not deprecated",
        ],
    );
    assert_valid("interface I { f: Int @deprecated } type T implements I { f: Int @deprecated }");
    assert_valid("interface I { f: Int @deprecated } type T implements I { f: Int }");
    assert_valid(
        "interface I { f: Int @deprecated } interface J implements I { f: Int @deprecated } type T implements I & J { f: Int @deprecated }",
    );
}

/// `@oneOf` must not be provided by an input object extension.
#[test]
fn one_of_must_not_be_provided_by_an_input_object_extension() {
    assert_errors(
        "input A { x: Int } extend input A @oneOf { y: Int }",
        &["2:35 `@oneOf` must not be provided by an extension of input object `A`"],
    );
    assert_errors(
        "input A { x: Int } extend input A @oneOf",
        &["2:35 `@oneOf` must not be provided by an extension of input object `A`"],
    );
    assert_valid("input A @oneOf { x: Int } extend input A { y: Int }");
}

/// Built-in scalars must not provide a specification URL, and directives applied by their extensions are validated.
#[test]
fn built_in_scalar_extensions_are_validated() {
    assert_errors(
        "extend scalar Int @specifiedBy(url: \"https://example.com/int\")",
        &["2:19 built-in scalar `Int` must not provide a specification URL"],
    );
    assert_errors(
        "extend scalar Int @undefined",
        &["2:19 cannot find directive `@undefined` in this document"],
    );
    assert_errors(
        "directive @o on OBJECT extend scalar Int @o",
        &["2:42 o directive is not supported for SCALAR location"],
    );
    assert_valid("directive @s on SCALAR extend scalar Int @s");
    assert_valid("scalar S @specifiedBy(url: \"https://example.com/s\")");
}

/// A schema definition has a body, and braces on a schema extension contain at least one root operation type.
#[test]
fn schema_definition_needs_a_body_and_extension_braces_need_root_operation_types() {
    assert_has_error(
        "directive @d on SCHEMA\nschema @d\nextend schema { query: Query }",
        "4:1 syntax error: expected Root Operation Type Definitions in braces",
    );
    assert_has_error(
        "directive @d on SCHEMA\nschema @d",
        "3:10 syntax error: expected Root Operation Type Definitions in braces",
    );
    assert_errors(
        "directive @d on SCHEMA extend schema @d { }",
        &["2:43 syntax error: expected Root Operation Type Definition"],
    );
    assert_errors(
        "extend schema { }",
        &["2:18 syntax error: expected directives or Root Operation Type Definition"],
    );
    assert_valid("directive @d on SCHEMA extend schema @d");
    assert_valid("directive @d on SCHEMA extend schema @d { mutation: M } type M { a: Int }");
}
