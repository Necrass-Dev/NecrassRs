//! Float input coercion: values round to the nearest double, and only values
//! that overflow to infinity are rejected.
use reed_compiler::response::{JsonMap, JsonValue};
use reed_compiler::{request::coerce_variable_values, ExecutableDocument, Schema};

const SDL: &str = "type Query { f(x: Float): Float }";

/// Validates and coerces `$v` declared with `default` and supplied as the JSON text `supplied`.
fn coerce(default: Option<&str>, supplied: Option<&str>) -> Result<JsonValue, String> {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let default = default.map_or(String::new(), |text| format!(" = {text}"));
    let document = ExecutableDocument::parse_and_validate(
        &schema,
        format!("query($v: Float{default}) {{ f(x: $v) }}"),
        "query.graphql",
    )
    .map_err(|error| format!("{error:?}"))?;
    let supplied: JsonMap = match supplied {
        Some(text) => serde_json::from_str(&format!("{{\"v\":{text}}}")).unwrap(),
        None => JsonMap::new(),
    };
    coerce_variable_values(&schema, document.operations.get(None).unwrap(), &supplied)
        .map(|coerced| coerced["v"].clone())
        .map_err(|error| format!("{error:?}"))
}

fn assert_coerced(text: &str, coerced: Result<JsonValue, String>, expected: f64) {
    let coerced = coerced.unwrap_or_else(|error| panic!("{text} was rejected: {error}"));
    assert_eq!(
        coerced.as_f64().map(f64::to_bits),
        Some(expected.to_bits()),
        "{text} coerced to {coerced}"
    );
}

const FLOAT_NOTATION: &[(&str, f64)] = &[
    ("9007199254740991.0", 9007199254740991.0),
    ("123456789012345.67", 123456789012345.67),
    ("9007199254740993.0", 9007199254740992.0),
    ("0.1", 0.1),
    ("5e-324", 5e-324),
    ("1.7976931348623157e308", f64::MAX),
];

#[test]
fn float_literals_coerce_to_the_nearest_double() {
    for &(text, expected) in FLOAT_NOTATION {
        assert_coerced(text, coerce(Some(text), None), expected);
    }
}

#[test]
fn float_variables_coerce_to_the_nearest_double() {
    for &(text, expected) in FLOAT_NOTATION {
        assert_coerced(text, coerce(None, Some(text)), expected);
    }
}

#[test]
fn integer_float_variables_are_accepted_until_they_overflow() {
    let cases: &[(&str, f64)] = &[
        ("9007199254740991", 9007199254740991.0),
        ("9007199254740992", 9007199254740992.0),
        ("9007199254740993", 9007199254740992.0),
        ("-9007199254740993", -9007199254740992.0),
        ("9223372036854775807", i64::MAX as f64),
        ("-9223372036854775808", i64::MIN as f64),
        ("18446744073709551615", u64::MAX as f64),
    ];
    for &(text, expected) in cases {
        assert_coerced(text, coerce(None, Some(text)), expected);
        assert_coerced(text, coerce(Some(text), None), expected);
        // The value keeps the integer form it was supplied in.
        let supplied: JsonValue = serde_json::from_str(text).unwrap();
        assert_eq!(coerce(None, Some(text)).unwrap(), supplied, "{text}");
    }
}

#[test]
fn float_literals_that_overflow_to_infinity_are_rejected() {
    for text in ["1e400", "-1e400"] {
        coerce(Some(text), None).expect_err(text);
    }
}
