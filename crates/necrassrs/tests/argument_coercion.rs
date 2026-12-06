//! Argument coercion for variables without a runtime value, explicit nulls, and
//! nested list inputs, following CoerceArgumentValues and the input coercion
//! tables for input objects and lists.

use std::sync::Mutex;

use futures::{StreamExt, executor::block_on, stream};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceStream, Valid, execute, subscribe,
};
use serde_json::{Value, json};

const SDL: &str = r#"
input Example { a: String b: Int! }
input Defaults { required: Int! = 1 optional: Int = 2 }
type Query {
    f(
        defaulted: Int = 7
        plain: Int
        list: [Int]
        nested: [[Int]]
        example: Example
        defaults: Defaults
    ): Int
}
type Subscription { s(defaulted: Int = 7): Int }
"#;

/// Records the arguments each resolver and source stream call receives.
#[derive(Default)]
struct Recorder {
    arguments: Mutex<Vec<Value>>,
}

impl Recorder {
    fn record(&self, arguments: &JsonMap) {
        let arguments = serde_json::to_value(arguments).unwrap();
        self.arguments.lock().unwrap().push(arguments);
    }
}

impl Dispatcher<()> for Recorder {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        self.record(arguments);
        Ok(ResolvedValue::Json(JsonValue::Null))
    }

    async fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        _: &'stream (),
        _: FieldCoordinate<'call>,
        arguments: &'call JsonMap,
        _: &'call ScalarLiteralMap,
    ) -> Result<SourceStream<'stream, ResolvedValue<()>>, ResolverError>
    where
        'stream: 'call,
    {
        self.record(arguments);
        Ok(SourceStream::from_stream(stream::empty()))
    }
}

fn schema() -> Valid<Schema> {
    Schema::parse_and_validate(SDL, "schema.graphql").unwrap()
}

fn request(document: &str, variables: Value) -> Request {
    Request::new(document).with_variables(serde_json::from_value(variables).unwrap())
}

/// Executes a query and returns the arguments of each resolver call with the
/// response.
fn query(document: &str, variables: Value) -> (Vec<Value>, Value) {
    let schema = schema();
    let recorder = Recorder::default();
    let response = block_on(execute(
        &schema,
        &request(document, variables),
        &recorder,
        &(),
    ));
    let response = serde_json::to_value(response).unwrap();
    (recorder.arguments.into_inner().unwrap(), response)
}

/// Executes a query that must succeed and returns the arguments `f` received.
fn arguments(document: &str, variables: Value) -> Value {
    let (mut calls, response) = query(document, variables);
    assert_eq!(response, json!({ "data": { "f": null } }), "{document}");
    assert_eq!(calls.len(), 1, "{document}");
    calls.remove(0)
}

/// Returns the coerced value of one argument, or `None` when it is absent.
fn argument(document: &str, variables: Value, name: &str) -> Option<Value> {
    arguments(document, variables).get(name).cloned()
}

#[test]
fn variable_without_a_value_uses_the_argument_default() {
    let document = "query($v: Int) { f(defaulted: $v) }";
    assert_eq!(argument(document, json!({}), "defaulted"), Some(json!(7)));
    assert_eq!(
        argument(document, json!({ "v": 5 }), "defaulted"),
        Some(json!(5))
    );
}

#[test]
fn variable_without_a_value_or_argument_default_leaves_the_argument_absent() {
    let document = "query($v: Int) { f(plain: $v) }";
    assert_eq!(arguments(document, json!({})), json!({ "defaulted": 7 }));
    assert_eq!(
        argument(document, json!({ "v": null }), "plain"),
        Some(Value::Null)
    );
}

#[test]
fn explicit_null_overrides_the_argument_default() {
    assert_eq!(
        argument("{ f(defaulted: null) }", json!({}), "defaulted"),
        Some(Value::Null)
    );
    assert_eq!(
        argument(
            "query($v: Int) { f(defaulted: $v) }",
            json!({ "v": null }),
            "defaulted"
        ),
        Some(Value::Null)
    );
}

#[test]
fn input_object_literal_fields_follow_the_coercion_table() {
    let cases = [
        ("{ f(example: { b: 123 }) }", json!({}), json!({ "b": 123 })),
        (
            "{ f(example: { a: null, b: 123 }) }",
            json!({}),
            json!({ "a": null, "b": 123 }),
        ),
        (
            "query($var: String) { f(example: { a: $var, b: 123 }) }",
            json!({ "var": null }),
            json!({ "a": null, "b": 123 }),
        ),
        (
            "query($var: String) { f(example: { a: $var, b: 123 }) }",
            json!({}),
            json!({ "b": 123 }),
        ),
    ];
    for (document, variables, expected) in cases {
        assert_eq!(
            argument(document, variables.clone(), "example"),
            Some(expected),
            "{document} with {variables}"
        );
    }
}

#[test]
fn variable_without_a_value_uses_the_input_field_default() {
    let document = "query($v: Int) { f(defaults: { required: $v, optional: $v }) }";
    assert_eq!(
        argument(document, json!({}), "defaults"),
        Some(json!({ "required": 1, "optional": 2 }))
    );
    assert_eq!(
        argument(document, json!({ "v": 4 }), "defaults"),
        Some(json!({ "required": 4, "optional": 4 }))
    );
}

#[test]
fn null_variable_for_a_defaulted_non_null_input_field_is_an_execution_error() {
    let (calls, response) = query(
        "query($v: Int) { f(defaults: { required: $v }) }",
        json!({ "v": null }),
    );
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(response["data"], json!({ "f": null }), "{response}");
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{response}");
    assert_eq!(
        errors[0]["message"],
        "null variable '$v' for non-null type 'Int!'"
    );
    assert_eq!(errors[0]["path"], json!(["f"]));
}

#[test]
fn list_item_variable_without_a_value_is_null() {
    let document = "query($v: Int) { f(list: [1, $v]) }";
    assert_eq!(
        argument(document, json!({}), "list"),
        Some(json!([1, null]))
    );
    assert_eq!(
        argument(document, json!({ "v": 2 }), "list"),
        Some(json!([1, 2]))
    );
}

#[test]
fn nested_list_literals_follow_the_coercion_table() {
    let cases = [
        ("[[1], [2, 3]]", json!([[1], [2, 3]])),
        ("[1, 2, 3]", json!([[1], [2], [3]])),
        ("[1, null, 3]", json!([[1], null, [3]])),
        ("1", json!([[1]])),
        ("null", Value::Null),
    ];
    for (literal, expected) in cases {
        let document = format!("{{ f(nested: {literal}) }}");
        assert_eq!(argument(&document, json!({}), "nested"), Some(expected));
    }
}

#[test]
fn nested_list_literal_with_an_incorrect_item_is_rejected() {
    let (calls, response) = query(r#"{ f(nested: [[1], ["b"]]) }"#, json!({}));
    assert!(calls.is_empty(), "{calls:?}");
    assert!(response.get("data").is_none(), "{response}");
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{response}");
    assert_eq!(
        errors[0]["message"],
        "expected value of type Int, found a string"
    );
    assert_eq!(errors[0]["locations"], json!([{ "line": 1, "column": 20 }]));
}

/// Subscribes and returns the arguments the source stream received.
fn subscription_arguments(document: &str, variables: Value) -> Vec<Value> {
    let schema = schema();
    let recorder = Recorder::default();
    let request = request(document, variables);
    let mut responses = block_on(subscribe(&schema, &request, &recorder, &()))
        .unwrap_or_else(|response| panic!("{}", serde_json::to_value(response).unwrap()));
    assert!(block_on(responses.next()).is_none());
    drop(responses);
    recorder.arguments.into_inner().unwrap()
}

#[test]
fn subscription_source_receives_argument_defaults_and_variables() {
    let document = "subscription($v: Int) { s(defaulted: $v) }";
    let cases = [
        ("subscription { s }", json!({}), json!({ "defaulted": 7 })),
        (document, json!({}), json!({ "defaulted": 7 })),
        (document, json!({ "v": 5 }), json!({ "defaulted": 5 })),
    ];
    for (document, variables, expected) in cases {
        assert_eq!(
            subscription_arguments(document, variables.clone()),
            [expected],
            "{document} with {variables}"
        );
    }
}
