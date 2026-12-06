//! `@include` and `@skip` treat a variable `if` argument as `true` only when the
//! variable's coerced value is `true`, as CollectFields in the GraphQL
//! specification requires. A null variable therefore excludes a selection
//! under `@include` and keeps it under `@skip`.
//!
//! Validation only allows a nullable variable in the `Boolean!` `if` position
//! when the variable has a default, so a null value reaches execution when the
//! request explicitly overrides that default with null.

use futures::{StreamExt, executor::block_on, stream};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, Request, ResolvedObject, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceEvent, SourceStream, Valid, execute, subscribe,
};
use serde_json::{Value, json};

const SDL: &str = r#"
type Query { a: String b: String node: Node }
type Subscription { node: Node! }
type Node { a: String b: String }
"#;

struct TestDispatcher;

impl Dispatcher<()> for TestDispatcher {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        Ok(match coordinate.field {
            "node" => ResolvedValue::Object(Box::new(Node)),
            field => ResolvedValue::Json(field.into()),
        })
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
        Ok(SourceStream::from_stream(stream::iter([
            SourceEvent::Value(ResolvedValue::Object(Box::new(Node))),
        ])))
    }
}

struct Node;

impl ResolvedObject<()> for Node {
    fn type_name(&self) -> &'static str {
        "Node"
    }

    fn resolve<'a>(
        &'a self,
        _: &'a (),
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<ResolvedValue<()>, ResolverError>> + Send + 'a>>
    {
        let field = coordinate.field;
        Box::pin(async move { Ok(ResolvedValue::Json(field.into())) })
    }
}

fn schema() -> Valid<Schema> {
    Schema::parse_and_validate(SDL, "schema.graphql").unwrap()
}

fn request(document: &str, variables: Value) -> Request {
    Request::new(document).with_variables(serde_json::from_value(variables).unwrap())
}

fn query(document: &str, variables: Value) -> Value {
    let schema = schema();
    let response = block_on(execute(
        &schema,
        &request(document, variables),
        &TestDispatcher,
        &(),
    ));
    serde_json::to_value(response).unwrap()
}

#[track_caller]
fn assert_data(document: &str, variables: Value, expected: Value) {
    assert_eq!(
        query(document, variables.clone()),
        json!({ "data": expected }),
        "document: {document}, variables: {variables}"
    );
}

#[test]
fn include_with_explicit_null_overriding_true_default_excludes_field() {
    assert_data(
        "query($t: Boolean = true) { a @include(if: $t) b }",
        json!({ "t": null }),
        json!({ "b": "b" }),
    );
}

#[test]
fn skip_with_explicit_null_overriding_true_default_includes_field() {
    assert_data(
        "query($t: Boolean = true) { a @skip(if: $t) b }",
        json!({ "t": null }),
        json!({ "a": "a", "b": "b" }),
    );
}

#[test]
fn explicit_null_with_false_default_excludes_under_include_and_keeps_under_skip() {
    assert_data(
        "query($f: Boolean = false) { a @include(if: $f) b @skip(if: $f) }",
        json!({ "f": null }),
        json!({ "b": "b" }),
    );
}

#[test]
fn nullable_variable_without_default_is_rejected_before_execution() {
    for (document, variables) in [
        (
            "query($v: Boolean) { a @include(if: $v) b }",
            json!({ "v": null }),
        ),
        ("query($v: Boolean) { a @include(if: $v) b }", json!({})),
        (
            "query($v: Boolean) { a @skip(if: $v) b }",
            json!({ "v": null }),
        ),
        ("query($v: Boolean) { a @skip(if: $v) b }", json!({})),
    ] {
        let response = query(document, variables);
        assert!(response.get("data").is_none(), "{response}");
        assert_eq!(
            response["errors"].as_array().unwrap().len(),
            1,
            "{response}"
        );
    }
}

#[test]
fn boolean_variables_defaults_and_literals_decide_inclusion() {
    let included = json!({ "a": "a", "b": "b" });
    let excluded = json!({ "b": "b" });
    let cases = [
        (
            "query($v: Boolean!) { a @include(if: $v) b }",
            json!({ "v": true }),
            &included,
        ),
        (
            "query($v: Boolean!) { a @include(if: $v) b }",
            json!({ "v": false }),
            &excluded,
        ),
        (
            "query($v: Boolean = false) { a @include(if: $v) b }",
            json!({ "v": true }),
            &included,
        ),
        (
            "query($v: Boolean = true) { a @include(if: $v) b }",
            json!({ "v": false }),
            &excluded,
        ),
        (
            "query($v: Boolean = true) { a @include(if: $v) b }",
            json!({}),
            &included,
        ),
        (
            "query($v: Boolean = false) { a @include(if: $v) b }",
            json!({}),
            &excluded,
        ),
        ("{ a @include(if: true) b }", json!({}), &included),
        ("{ a @include(if: false) b }", json!({}), &excluded),
        (
            "query($v: Boolean!) { a @skip(if: $v) b }",
            json!({ "v": true }),
            &excluded,
        ),
        (
            "query($v: Boolean!) { a @skip(if: $v) b }",
            json!({ "v": false }),
            &included,
        ),
        (
            "query($v: Boolean = true) { a @skip(if: $v) b }",
            json!({}),
            &excluded,
        ),
        (
            "query($v: Boolean = false) { a @skip(if: $v) b }",
            json!({}),
            &included,
        ),
        ("{ a @skip(if: true) b }", json!({}), &excluded),
        ("{ a @skip(if: false) b }", json!({}), &included),
        (
            "query($v: Boolean!) { a @skip(if: $v) @include(if: $v) b }",
            json!({ "v": false }),
            &excluded,
        ),
    ];
    for (document, variables, expected) in cases {
        assert_data(document, variables, expected.clone());
    }
}

#[test]
fn null_variables_apply_to_inline_fragments() {
    assert_data(
        "query($t: Boolean = true) { ... @include(if: $t) { a } b }",
        json!({ "t": null }),
        json!({ "b": "b" }),
    );
    assert_data(
        "query($t: Boolean = true) { ... on Query @skip(if: $t) { a } b }",
        json!({ "t": null }),
        json!({ "a": "a", "b": "b" }),
    );
    assert_data(
        "query($t: Boolean = true) { ... @include(if: $t) { a } b }",
        json!({}),
        json!({ "a": "a", "b": "b" }),
    );
}

#[test]
fn null_variables_apply_to_fragment_spreads() {
    let fragment = " fragment F on Query { a }";
    assert_data(
        &format!("query($t: Boolean = true) {{ ...F @include(if: $t) b }}{fragment}"),
        json!({ "t": null }),
        json!({ "b": "b" }),
    );
    assert_data(
        &format!("query($t: Boolean = true) {{ ...F @skip(if: $t) b }}{fragment}"),
        json!({ "t": null }),
        json!({ "a": "a", "b": "b" }),
    );
    assert_data(
        &format!("query($t: Boolean = true) {{ ...F @include(if: $t) b }}{fragment}"),
        json!({}),
        json!({ "a": "a", "b": "b" }),
    );
}

#[test]
fn null_variables_apply_to_nested_selections() {
    assert_data(
        "query($t: Boolean = true) { node { a @include(if: $t) b @skip(if: $t) } }",
        json!({ "t": null }),
        json!({ "node": { "b": "b" } }),
    );
}

/// Validation rejects `@skip` and `@include` on subscription root fields, so
/// the null case is reachable only in selections below the root field.
#[test]
fn null_variables_apply_to_subscription_event_selections() {
    let schema = schema();
    let request = request(
        "subscription($t: Boolean = true) { node { a @include(if: $t) b @skip(if: $t) } }",
        json!({ "t": null }),
    );
    let mut responses = match block_on(subscribe(&schema, &request, &TestDispatcher, &())) {
        Ok(responses) => responses,
        Err(response) => panic!(
            "subscription rejected: {}",
            serde_json::to_value(response).unwrap()
        ),
    };
    let response = block_on(responses.next())
        .expect("missing response")
        .expect("unexpected terminal error");
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({ "data": { "node": { "b": "b" } } })
    );
}

const INTROSPECTION_INCLUDE: &str = r#"query($t: Boolean = true) {
    __schema { queryType { name @include(if: $t) kind } }
    __type(name: "Query") { name @include(if: $t) }
}"#;

const INTROSPECTION_SKIP: &str = r#"query($t: Boolean = true) {
    __schema { queryType { name @skip(if: $t) kind } }
    __type(name: "Query") { name @skip(if: $t) }
}"#;

#[test]
fn introspection_include_with_explicit_null_variable_excludes_field() {
    assert_data(
        INTROSPECTION_INCLUDE,
        json!({ "t": null }),
        json!({
            "__schema": { "queryType": { "kind": "OBJECT" } },
            "__type": {},
        }),
    );
}

#[test]
fn introspection_skip_with_explicit_null_variable_includes_field() {
    assert_data(
        INTROSPECTION_SKIP,
        json!({ "t": null }),
        json!({
            "__schema": { "queryType": { "name": "Query", "kind": "OBJECT" } },
            "__type": { "name": "Query" },
        }),
    );
}

#[test]
fn introspection_boolean_variables_decide_inclusion() {
    let included = json!({
        "__schema": { "queryType": { "name": "Query", "kind": "OBJECT" } },
        "__type": { "name": "Query" },
    });
    let excluded = json!({
        "__schema": { "queryType": { "kind": "OBJECT" } },
        "__type": {},
    });
    let cases = [
        (INTROSPECTION_INCLUDE, json!({}), &included),
        (INTROSPECTION_INCLUDE, json!({ "t": true }), &included),
        (INTROSPECTION_INCLUDE, json!({ "t": false }), &excluded),
        (INTROSPECTION_SKIP, json!({}), &excluded),
        (INTROSPECTION_SKIP, json!({ "t": true }), &excluded),
        (INTROSPECTION_SKIP, json!({ "t": false }), &included),
    ];
    for (document, variables, expected) in cases {
        assert_data(document, variables, expected.clone());
    }
}
