//! Variable coercion of built-in scalars, enums, input objects, and null values at
//! the public Reed boundary.
use reed_compiler::response::{serde_json_bytes::json, JsonMap, JsonValue};
use reed_compiler::{
    request::coerce_variable_values, validation::Valid, ExecutableDocument, Schema,
};

const SDL: &str = r#"
    enum Color { RED GREEN }
    input Pair { first: Int! second: String }
    input Choice @oneOf { number: Int text: String }
    type Query {
        f(int: Int, float: Float, boolean: Boolean, id: ID, color: Color, pair: Pair, choice: Choice): Int
    }
"#;

/// Validates `query` and coerces `variables`, returning the error message on failure.
fn coerce(query: &str, variables: JsonValue) -> Result<Valid<JsonMap>, String> {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let document = ExecutableDocument::parse_and_validate(&schema, query, "query.graphql").unwrap();
    let variables = variables.as_object().unwrap().clone();
    coerce_variable_values(&schema, document.operations.get(None).unwrap(), &variables)
        .map_err(|error| error.message().to_string())
}

/// Coerces `value` supplied for `$v: ty`, passed to the argument `argument`.
fn coerce_one(ty: &str, argument: &str, value: JsonValue) -> Result<JsonValue, String> {
    coerce(
        &format!("query($v: {ty}) {{ f({argument}: $v) }}"),
        json!({ "v": value }),
    )
    .map(|values| values["v"].clone())
}

#[track_caller]
fn assert_accepted(ty: &str, argument: &str, accepted: &[(JsonValue, JsonValue)]) {
    for (value, expected) in accepted {
        assert_eq!(
            coerce_one(ty, argument, value.clone()).as_ref(),
            Ok(expected),
            "{ty}: {value}"
        );
    }
}

/// Asserts that every value is rejected as one that cannot be coerced to `ty`.
#[track_caller]
fn assert_not_coercible(ty: &str, argument: &str, rejected: &[JsonValue]) {
    for value in rejected {
        assert_eq!(
            coerce_one(ty, argument, value.clone()),
            Err(format!("could not coerce variable v: {value} to type {ty}")),
            "{ty}: {value}"
        );
    }
}

#[test]
fn enum_variables_accept_only_member_names() {
    assert_accepted(
        "Color",
        "color",
        &[
            (json!("RED"), json!("RED")),
            (json!("GREEN"), json!("GREEN")),
        ],
    );
    assert_not_coercible(
        "Color",
        "color",
        &[
            json!("BLUE"),
            json!("red"),
            json!(0),
            json!(true),
            json!({ "RED": true }),
        ],
    );
}

#[test]
fn boolean_variables_reject_non_boolean_values() {
    assert_accepted(
        "Boolean",
        "boolean",
        &[(json!(true), json!(true)), (json!(false), json!(false))],
    );
    assert_not_coercible(
        "Boolean",
        "boolean",
        &[json!("true"), json!(1), json!(0), json!({})],
    );
}

#[test]
fn int_variables_reject_strings_and_booleans() {
    assert_accepted("Int", "int", &[(json!(1), json!(1))]);
    assert_not_coercible("Int", "int", &[json!("1"), json!(true), json!(false)]);
}

#[test]
fn float_variables_reject_booleans() {
    assert_accepted("Float", "float", &[(json!(1.5), json!(1.5))]);
    assert_not_coercible("Float", "float", &[json!(true), json!(false)]);
}

#[test]
fn id_variables_reject_booleans_and_objects() {
    assert_accepted(
        "ID",
        "id",
        &[(json!("a"), json!("a")), (json!(7), json!(7))],
    );
    assert_not_coercible("ID", "id", &[json!(true), json!({}), json!({ "id": "a" })]);
}

#[test]
fn input_object_variables_reject_non_object_values() {
    assert_accepted(
        "Pair",
        "pair",
        &[(json!({ "first": 1 }), json!({ "first": 1 }))],
    );
    assert_not_coercible(
        "Pair",
        "pair",
        &[
            json!(1),
            json!("first"),
            json!(true),
            json!([{ "first": 1 }]),
        ],
    );
}

#[test]
fn input_object_variables_require_non_null_fields() {
    assert_accepted(
        "Pair",
        "pair",
        &[(
            json!({ "first": 1, "second": "x" }),
            json!({ "first": 1, "second": "x" }),
        )],
    );
    for value in [json!({}), json!({ "second": "x" })] {
        assert_eq!(
            coerce_one("Pair", "pair", value.clone()),
            Err("Missing value for non-null input object field Pair.first".to_owned()),
            "{value}"
        );
    }
    assert_eq!(
        coerce_one("Pair", "pair", json!({ "first": null })),
        Err("null value for input field Pair.first of non-null type Int!".to_owned())
    );
}

#[test]
fn one_of_variables_reject_non_object_values() {
    assert_accepted(
        "Choice",
        "choice",
        &[(json!({ "number": 1 }), json!({ "number": 1 }))],
    );
    assert_not_coercible(
        "Choice",
        "choice",
        &[
            json!(1),
            json!("number"),
            json!(true),
            json!([{ "number": 1 }]),
        ],
    );
}

#[test]
fn null_defaults_and_explicit_nulls_are_present_as_null() {
    let with_default = |default: &str, variables: JsonValue| {
        coerce(
            &format!("query($v: Int{default}) {{ f(int: $v) }}"),
            variables,
        )
        .unwrap()
    };
    // A null default supplies an explicit null; without a default the variable stays absent.
    assert_eq!(
        with_default(" = null", json!({})).get("v"),
        Some(&JsonValue::Null)
    );
    assert_eq!(with_default("", json!({})).get("v"), None);
    // A supplied null overrides the default, which applies only when no value is supplied.
    assert_eq!(
        with_default(" = 1", json!({ "v": null })).get("v"),
        Some(&JsonValue::Null)
    );
    assert_eq!(with_default(" = 1", json!({})).get("v"), Some(&json!(1)));
}

#[test]
fn values_for_undefined_variables_are_ignored() {
    let values = coerce(
        "query($v: Int) { f(int: $v) }",
        json!({ "v": 1, "unknown": { "nested": [true] }, "color": "BLUE" }),
    )
    .unwrap();
    assert_eq!(JsonValue::Object(values.into_inner()), json!({ "v": 1 }));
}
