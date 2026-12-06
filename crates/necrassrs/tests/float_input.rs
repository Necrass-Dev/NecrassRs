//! Float input values reach resolvers as the nearest double, and only values that
//! overflow to infinity are rejected.

use std::sync::Mutex;

use futures::executor::block_on;
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceStream, execute,
};
use serde_json::Value;

#[derive(Default)]
struct Recorder {
    arguments: Mutex<Vec<JsonValue>>,
}

impl Dispatcher<()> for Recorder {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        let value = arguments.get("x").cloned().unwrap_or(JsonValue::Null);
        self.arguments.lock().unwrap().push(value);
        Ok(ResolvedValue::Json(JsonValue::Null))
    }

    async fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        _: &'stream (),
        _: FieldCoordinate<'call>,
        _: &'call JsonMap,
        _: &'call ScalarLiteralMap,
    ) -> Result<SourceStream<'stream, ResolvedValue<()>>, ResolverError>
    where
        'stream: 'call,
    {
        unreachable!("no subscriptions")
    }
}

/// Executes `request` and returns the argument each resolver call received.
fn run(request: Request) -> (Vec<JsonValue>, Value) {
    let schema =
        Schema::parse_and_validate("type Query { f(x: Float): Float }", "schema.graphql").unwrap();
    let recorder = Recorder::default();
    let response = block_on(execute(&schema, &request, &recorder, &()));
    let response = serde_json::to_value(response).unwrap();
    (recorder.arguments.into_inner().unwrap(), response)
}

fn literal(text: &str) -> (Vec<JsonValue>, Value) {
    run(Request::new(format!("{{ f(x: {text}) }}")))
}

/// Parses the variables from JSON text, as an HTTP adapter does.
fn variable(text: &str) -> (Vec<JsonValue>, Value) {
    let variables: JsonMap = serde_json::from_str(&format!("{{\"v\":{text}}}")).unwrap();
    run(Request::new("query($v: Float) { f(x: $v) }").with_variables(variables))
}

fn assert_received(text: &str, (arguments, response): (Vec<JsonValue>, Value), expected: f64) {
    assert!(response.get("errors").is_none(), "{text}: {response}");
    assert_eq!(arguments.len(), 1, "{text}");
    assert_eq!(
        arguments[0].as_f64().map(f64::to_bits),
        Some(expected.to_bits()),
        "{text} arrived as {}",
        arguments[0]
    );
}

const FLOAT_NOTATION: &[(&str, f64)] = &[
    ("9007199254740991.0", 9007199254740991.0),
    ("123456789012345.67", 123456789012345.67),
    ("9007199254740993.0", 9007199254740992.0),
    ("-9007199254740991.0", -9007199254740991.0),
    ("0.1", 0.1),
    ("5e-324", 5e-324),
    ("1.7976931348623157e308", f64::MAX),
];

#[test]
fn float_literals_arrive_as_the_nearest_double() {
    for &(text, expected) in FLOAT_NOTATION {
        let received = literal(text);
        assert!(received.0[0].is_f64(), "{text} must keep its float form");
        assert_received(text, received, expected);
    }
}

#[test]
fn float_variables_arrive_as_the_nearest_double() {
    for &(text, expected) in FLOAT_NOTATION {
        let received = variable(text);
        assert!(received.0[0].is_f64(), "{text} must keep its float form");
        assert_received(text, received, expected);
    }
}

#[test]
fn integer_float_inputs_are_accepted_until_they_overflow() {
    let cases: &[(&str, f64)] = &[
        ("9007199254740991", 9007199254740991.0),
        ("9007199254740992", 9007199254740992.0),
        ("9007199254740993", 9007199254740992.0),
        ("-9007199254740993", -9007199254740992.0),
        ("9223372036854775807", i64::MAX as f64),
        ("-9223372036854775808", i64::MIN as f64),
        ("18446744073709551615", u64::MAX as f64),
        ("18446744073709551616", 18446744073709551616.0),
    ];
    for &(text, expected) in cases {
        assert_received(text, literal(text), expected);
        assert_received(text, variable(text), expected);
    }
}

#[test]
fn integer_float_inputs_keep_the_form_they_are_received_in() {
    for text in ["9007199254740993", "18446744073709551615"] {
        let expected: JsonValue = serde_json::from_str(text).unwrap();
        assert_eq!(literal(text).0, std::slice::from_ref(&expected), "{text}");
        assert_eq!(variable(text).0, [expected], "{text}");
    }
}

#[test]
fn float_literals_that_overflow_to_infinity_are_rejected() {
    let integer_overflow = format!("1{}", "0".repeat(400));
    for text in ["1e400", "-1e400", integer_overflow.as_str()] {
        let (arguments, response) = literal(text);
        assert!(arguments.is_empty(), "{text} reached the resolver");
        assert!(response["errors"].is_array(), "{text}: {response}");
        assert!(response.get("data").is_none(), "{text}: {response}");
    }
}
