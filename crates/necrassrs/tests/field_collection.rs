//! Field collection in execution: `@skip` and `@include`, fragment type
//! conditions, fragment deduplication, empty selection sets, and response key
//! order, following CollectFields in the GraphQL specification.
//!
//! Response key order is asserted on the serialized text because parsing the
//! response into a `serde_json::Value` would not preserve it.

use std::sync::Mutex;

use futures::{StreamExt, executor::block_on, stream};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, Request, ResolvedObject, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceEvent, SourceStream, Valid, execute, subscribe,
};

const SDL: &str = r#"
type Query {
  a: String
  b: String
  c: String
  node: Node
  dog: Pet
  rock: Pet
  namedDog: Named
  namedCat: Named
}
type Mutation { first: String second: String third: String }
type Subscription { events: Node }
type Node { a: String b: String }
interface Named { name: String }
type Dog implements Named { name: String bark: String }
type Cat implements Named { name: String meow: String }
type Rock { weight: String }
union Pet = Dog | Rock
"#;

/// Resolver calls recorded as `Type.field` coordinates.
type Log = Mutex<Vec<String>>;

fn record(log: &Log, entry: String) {
    log.lock().unwrap().push(entry);
}

struct TestDispatcher;

impl Dispatcher<Log> for TestDispatcher {
    async fn resolve<'a>(
        &'a self,
        log: &'a Log,
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> Result<ResolvedValue<Log>, ResolverError> {
        let FieldCoordinate { parent_type, field } = coordinate;
        if parent_type == "Mutation" {
            // Yielding between start and end exposes any overlap between
            // mutation root fields, which must execute serially.
            record(log, format!("start {parent_type}.{field}"));
            tokio::task::yield_now().await;
            record(log, format!("end {parent_type}.{field}"));
            return Ok(ResolvedValue::Json(field.into()));
        }
        record(log, format!("{parent_type}.{field}"));
        Ok(match field {
            "node" => object("Node"),
            "dog" | "namedDog" => object("Dog"),
            "rock" => object("Rock"),
            "namedCat" => object("Cat"),
            field => ResolvedValue::Json(field.into()),
        })
    }

    async fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        log: &'stream Log,
        coordinate: FieldCoordinate<'call>,
        _: &'call JsonMap,
        _: &'call ScalarLiteralMap,
    ) -> Result<SourceStream<'stream, ResolvedValue<Log>>, ResolverError>
    where
        'stream: 'call,
    {
        record(
            log,
            format!("{}.{}", coordinate.parent_type, coordinate.field),
        );
        Ok(SourceStream::from_stream(stream::iter([
            SourceEvent::Value(object("Node")),
        ])))
    }
}

fn object(type_name: &'static str) -> ResolvedValue<Log> {
    ResolvedValue::Object(Box::new(Object(type_name)))
}

/// An object of the given runtime type whose fields resolve to `Type.field`.
struct Object(&'static str);

impl ResolvedObject<Log> for Object {
    fn type_name(&self) -> &'static str {
        self.0
    }

    fn resolve<'a>(
        &'a self,
        log: &'a Log,
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<ResolvedValue<Log>, ResolverError>> + Send + 'a>,
    > {
        let entry = format!("{}.{}", coordinate.parent_type, coordinate.field);
        record(log, entry.clone());
        Box::pin(async move { Ok(ResolvedValue::Json(entry.into())) })
    }
}

fn schema() -> Valid<Schema> {
    Schema::parse_and_validate(SDL, "schema.graphql").unwrap()
}

/// Executes `document` and returns the serialized response with the resolver
/// calls in the order they started.
fn run(document: &str, variables: serde_json::Value) -> (String, Vec<String>) {
    let schema = schema();
    let request = Request::new(document).with_variables(serde_json::from_value(variables).unwrap());
    let log = Log::default();
    let response = block_on(execute(&schema, &request, &TestDispatcher, &log));
    (
        serde_json::to_string(&response).unwrap(),
        log.into_inner().unwrap(),
    )
}

#[track_caller]
fn assert_response(document: &str, expected: &str) {
    assert_response_with(document, serde_json::json!({}), expected);
}

#[track_caller]
fn assert_response_with(document: &str, variables: serde_json::Value, expected: &str) {
    let (response, _) = run(document, variables.clone());
    assert_eq!(
        response, expected,
        "document: {document}, variables: {variables}"
    );
}

/// Resolver calls sorted, for query fields whose start order is unspecified.
fn sorted(mut log: Vec<String>) -> Vec<String> {
    log.sort();
    log
}

#[test]
fn skip_and_include_on_the_same_selection_both_must_allow_it() {
    let included = r#"{"data":{"a":"a","b":"b"}}"#;
    let excluded = r#"{"data":{"b":"b"}}"#;
    for (document, expected) in [
        ("{ a @skip(if: false) @include(if: true) b }", included),
        ("{ a @include(if: true) @skip(if: false) b }", included),
        ("{ a @skip(if: true) @include(if: true) b }", excluded),
        ("{ a @include(if: true) @skip(if: true) b }", excluded),
        ("{ a @skip(if: false) @include(if: false) b }", excluded),
        ("{ a @skip(if: true) @include(if: false) b }", excluded),
    ] {
        assert_response(document, expected);
    }
    let document = "query($s: Boolean!, $i: Boolean!) { a @skip(if: $s) @include(if: $i) b }";
    for (variables, expected) in [
        (serde_json::json!({ "s": false, "i": true }), included),
        (serde_json::json!({ "s": true, "i": true }), excluded),
        (serde_json::json!({ "s": false, "i": false }), excluded),
    ] {
        assert_response_with(document, variables, expected);
    }
}

#[test]
fn skip_and_include_apply_to_inline_fragments() {
    assert_response(
        "{ ... @skip(if: true) { a } ... on Query @skip(if: false) { b } ... @include(if: false) { c } }",
        r#"{"data":{"b":"b"}}"#,
    );
    assert_response(
        "{ ... @include(if: true) { a } ... on Query @include(if: false) { b } ... @skip(if: true) @include(if: true) { c } }",
        r#"{"data":{"a":"a"}}"#,
    );
    let document = "query($s: Boolean!) { ... on Query @skip(if: $s) { a } b }";
    assert_response_with(
        document,
        serde_json::json!({ "s": true }),
        r#"{"data":{"b":"b"}}"#,
    );
    assert_response_with(
        document,
        serde_json::json!({ "s": false }),
        r#"{"data":{"a":"a","b":"b"}}"#,
    );
}

#[test]
fn skip_applies_to_fragment_spreads() {
    let fragments = " fragment A on Query { a } fragment B on Query { b }";
    assert_response(
        &format!("{{ ...A @skip(if: true) ...B @skip(if: false) }}{fragments}"),
        r#"{"data":{"b":"b"}}"#,
    );
    let document = format!("query($s: Boolean!) {{ ...A @skip(if: $s) ...B }}{fragments}");
    assert_response_with(
        &document,
        serde_json::json!({ "s": true }),
        r#"{"data":{"b":"b"}}"#,
    );
    assert_response_with(
        &document,
        serde_json::json!({ "s": false }),
        r#"{"data":{"a":"a","b":"b"}}"#,
    );
}

#[test]
fn fragment_spread_twice_in_one_selection_set_is_collected_once() {
    let fragment = " fragment A on Query { a c }";
    let (response, log) = run(
        &format!("{{ ...A b ...A }}{fragment}"),
        serde_json::json!({}),
    );
    assert_eq!(response, r#"{"data":{"a":"a","c":"c","b":"b"}}"#);
    assert_eq!(sorted(log), ["Query.a", "Query.b", "Query.c"]);

    // A skipped spread does not mark the fragment as visited, so a later spread
    // of the same fragment still collects its fields at that later position.
    let (response, log) = run(
        &format!("{{ ...A @skip(if: true) b ...A }}{fragment}"),
        serde_json::json!({}),
    );
    assert_eq!(response, r#"{"data":{"b":"b","a":"a","c":"c"}}"#);
    assert_eq!(sorted(log), ["Query.a", "Query.b", "Query.c"]);
}

#[test]
fn named_fragment_with_non_applying_object_type_condition_is_skipped() {
    let (response, log) = run(
        "{ dog { __typename ...DogFields ...RockFields } rock { __typename ...DogFields ...RockFields } } \
         fragment DogFields on Dog { bark } fragment RockFields on Rock { weight }",
        serde_json::json!({}),
    );
    assert_eq!(
        response,
        r#"{"data":{"dog":{"__typename":"Dog","bark":"Dog.bark"},"rock":{"__typename":"Rock","weight":"Rock.weight"}}}"#
    );
    assert_eq!(
        sorted(log),
        ["Dog.bark", "Query.dog", "Query.rock", "Rock.weight"]
    );
}

#[test]
fn interface_type_condition_applies_only_to_implementing_object_types() {
    let (response, log) = run(
        "{ dog { ... on Named { name } ...NamedFields __typename } rock { ... on Named { name } ...NamedFields __typename } } \
         fragment NamedFields on Named { alias: name }",
        serde_json::json!({}),
    );
    assert_eq!(
        response,
        r#"{"data":{"dog":{"name":"Dog.name","alias":"Dog.name","__typename":"Dog"},"rock":{"__typename":"Rock"}}}"#
    );
    assert_eq!(
        sorted(log),
        ["Dog.name", "Dog.name", "Query.dog", "Query.rock"]
    );
}

#[test]
fn union_type_condition_applies_only_to_member_object_types() {
    let (response, log) = run(
        "{ namedDog { ... on Pet { __typename } ...PetFields name } namedCat { ... on Pet { __typename } ...PetFields name } } \
         fragment PetFields on Pet { kind: __typename ... on Dog { bark } }",
        serde_json::json!({}),
    );
    assert_eq!(
        response,
        r#"{"data":{"namedDog":{"__typename":"Dog","kind":"Dog","bark":"Dog.bark","name":"Dog.name"},"namedCat":{"name":"Cat.name"}}}"#
    );
    assert_eq!(
        sorted(log),
        [
            "Cat.name",
            "Dog.bark",
            "Dog.name",
            "Query.namedCat",
            "Query.namedDog"
        ]
    );
}

#[test]
fn field_with_empty_selection_set_completes_to_an_empty_object() {
    let (response, log) = run("{ node { } a }", serde_json::json!({}));
    assert_eq!(response, r#"{"data":{"node":{},"a":"a"}}"#);
    assert_eq!(sorted(log), ["Query.a", "Query.node"]);
}

#[test]
fn response_keys_follow_first_collection_across_fragments_and_excluded_selections() {
    assert_response(
        "{ c ...F z: c @skip(if: true) x: a ... on Query { b c } ...G @include(if: false) y: b } \
         fragment F on Query { a b } fragment G on Query { w: a }",
        r#"{"data":{"c":"c","a":"a","b":"b","x":"a","y":"b"}}"#,
    );
    assert_response(
        "{ dog { ...RockFields ... on Dog { bark } ... on Rock { weight } __typename ... on Named { name } } \
         rock { ... on Dog { bark } ...RockFields __typename ... on Named { name } } } \
         fragment RockFields on Rock { weight }",
        r#"{"data":{"dog":{"bark":"Dog.bark","__typename":"Dog","name":"Dog.name"},"rock":{"weight":"Rock.weight","__typename":"Rock"}}}"#,
    );
}

#[test]
fn descriptions_on_executable_definitions_do_not_change_the_result() {
    let plain = run(
        "query Q($v: Boolean = true) { a @include(if: $v) ...F } fragment F on Query { b }",
        serde_json::json!({}),
    );
    let described = run(
        r#"
        "Operation description"
        query Q("Variable description" $v: Boolean = true) { a @include(if: $v) ...F }
        """
        Fragment description
        """
        fragment F on Query { b }
        "#,
        serde_json::json!({}),
    );
    assert_eq!(plain.0, r#"{"data":{"a":"a","b":"b"}}"#);
    assert_eq!(described, plain);
}

#[test]
fn mutation_root_fields_reached_through_fragments_execute_serially_in_collected_order() {
    let (response, log) = run(
        "mutation { third ...M ... on Mutation { first } ...M } fragment M on Mutation { second }",
        serde_json::json!({}),
    );
    assert_eq!(
        response,
        r#"{"data":{"third":"third","second":"second","first":"first"}}"#
    );
    assert_eq!(
        log,
        [
            "start Mutation.third",
            "end Mutation.third",
            "start Mutation.second",
            "end Mutation.second",
            "start Mutation.first",
            "end Mutation.first",
        ]
    );
}

#[test]
fn aliased_subscription_root_field_creates_its_source_with_the_field_name() {
    let schema = schema();
    let request = Request::new("subscription { renamed: events { a } }");
    let log = Log::default();
    let mut responses = match block_on(subscribe(&schema, &request, &TestDispatcher, &log)) {
        Ok(responses) => responses,
        Err(response) => panic!(
            "subscription rejected: {}",
            serde_json::to_string(&response).unwrap()
        ),
    };
    let response = block_on(responses.next())
        .expect("missing response")
        .expect("unexpected terminal error");
    assert_eq!(
        serde_json::to_string(&response).unwrap(),
        r#"{"data":{"renamed":{"a":"Node.a"}}}"#
    );
    drop(responses);
    assert_eq!(log.into_inner().unwrap(), ["Subscription.events", "Node.a"]);
}
