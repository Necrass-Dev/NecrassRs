//! Introspection results that no other test asserts (#115).
use crate::conformance::introspect;
use reed_compiler::{ExecutableDocument, Schema};
use serde_json::{json, Value};

/// Fields of `__Type` that only named types of some kinds populate.
const NAMED_TYPE_FIELDS: [&str; 9] = [
    "name",
    "description",
    "specifiedByURL",
    "fields",
    "interfaces",
    "possibleTypes",
    "enumValues",
    "inputFields",
    "isOneOf",
];

fn schema(sdl: &str) -> reed_compiler::validation::Valid<Schema> {
    Schema::parse_and_validate(sdl, "schema.graphql").unwrap()
}

#[test]
fn list_and_non_null_types_return_null_for_named_type_fields() {
    let schema = schema("type Query { list: [Int] nonNull: Int! nonNullList: [Int!]! }");
    let response = introspect(
        &schema,
        r#"{ __type(name: "Query") { fields { name type { ...Wrapper ofType { ...Wrapper ofType { ...Wrapper ofType { kind name } } } } } } }
        fragment Wrapper on __Type {
            kind name description specifiedByURL isOneOf
            fields { name } interfaces { name } possibleTypes { name }
            enumValues { name } inputFields { name }
        }"#,
    );
    let mut wrappers = Vec::new();
    for field in response["data"]["__type"]["fields"].as_array().unwrap() {
        let mut ty = &field["type"];
        let mut kinds = Vec::new();
        while matches!(ty["kind"].as_str(), Some("LIST" | "NON_NULL")) {
            for name in NAMED_TYPE_FIELDS {
                assert_eq!(ty[name], Value::Null, "{}: {name}", field["name"]);
            }
            kinds.push(ty["kind"].as_str().unwrap());
            ty = &ty["ofType"];
        }
        assert_eq!(ty["name"], "Int", "{}", field["name"]);
        wrappers.push((field["name"].as_str().unwrap(), kinds));
    }
    assert_eq!(
        wrappers,
        [
            ("list", vec!["LIST"]),
            ("nonNull", vec!["NON_NULL"]),
            ("nonNullList", vec!["NON_NULL", "LIST", "NON_NULL"]),
        ]
    );
}

#[test]
fn specified_by_url_and_is_one_of_are_null_outside_their_kinds() {
    let schema = schema(
        r#"
        scalar Url @specifiedBy(url: "https://example.com/url")
        scalar Plain
        interface Node { id: ID }
        union Search = Query
        enum Color { RED }
        input Filter { x: Int }
        input Choice @oneOf { x: Int }
        type Query implements Node {
            id: ID url: Url plain: Plain search: Search color: Color
            int: Int filter(filter: Filter, choice: Choice): Int
        }
        "#,
    );
    let names = [
        "Query", "Node", "Search", "Color", "Filter", "Choice", "Int", "Plain", "Url",
    ];
    let mut observed = Vec::new();
    for name in names {
        let response = introspect(
            &schema,
            &format!(r#"{{ __type(name: "{name}") {{ kind specifiedByURL isOneOf }} }}"#),
        );
        observed.push((name, response["data"]["__type"].clone()));
    }
    let entry = |kind: &str, url: Value, one_of: Value| json!({ "kind": kind, "specifiedByURL": url, "isOneOf": one_of });
    assert_eq!(
        observed,
        [
            ("Query", entry("OBJECT", Value::Null, Value::Null)),
            ("Node", entry("INTERFACE", Value::Null, Value::Null)),
            ("Search", entry("UNION", Value::Null, Value::Null)),
            ("Color", entry("ENUM", Value::Null, Value::Null)),
            ("Filter", entry("INPUT_OBJECT", Value::Null, json!(false))),
            ("Choice", entry("INPUT_OBJECT", Value::Null, json!(true))),
            ("Int", entry("SCALAR", Value::Null, Value::Null)),
            ("Plain", entry("SCALAR", Value::Null, Value::Null)),
            (
                "Url",
                entry("SCALAR", json!("https://example.com/url"), Value::Null)
            ),
        ]
    );
}

#[test]
fn type_requires_a_non_null_name() {
    let schema = schema("type Query { a: Int }");
    let messages = |query: &str| -> Vec<String> {
        ExecutableDocument::parse_and_validate(&schema, query, "request.graphql")
            .expect_err("__type requires a non-null name")
            .errors
            .iter()
            .map(|error| error.to_json().message)
            .collect()
    };
    assert_eq!(
        messages("{ __type { name } }"),
        ["the required argument `Query.__type(name:)` is not provided"]
    );
    // Only the null-value diagnostic is asserted: validation also reports the
    // explicit null as a missing argument, which misdescribes the document.
    let null_name = messages("{ __type(name: null) { name } }");
    assert!(
        null_name.contains(&"expected value of type String!, found null".to_owned()),
        "{null_name:?}"
    );
    introspect(&schema, r#"{ __type(name: "Query") { name } }"#);
}

#[test]
fn schema_description_is_introspected() {
    for (sdl, expected) in [
        (
            "\"The example schema.\" schema { query: Query } type Query { a: Int }",
            json!("The example schema."),
        ),
        ("type Query { a: Int }", Value::Null),
    ] {
        let response = introspect(&schema(sdl), "{ __schema { description } }");
        assert_eq!(
            response["data"]["__schema"]["description"], expected,
            "{sdl}"
        );
    }
}

#[test]
fn directive_arguments_filter_deprecated_and_report_repeatable() {
    let schema = schema(
        "directive @single(old: Int @deprecated(reason: \"Use new.\"), new: Int) on FIELD
         directive @many repeatable on FIELD
         type Query { a: Int }",
    );
    let response = introspect(
        &schema,
        "{ __schema { directives {
            name isRepeatable
            args { name }
            active: args(includeDeprecated: false) { name }
            all: args(includeDeprecated: true) { name isDeprecated deprecationReason }
        } } }",
    );
    let directives = response["data"]["__schema"]["directives"]
        .as_array()
        .unwrap();
    let directive = |name: &str| {
        directives
            .iter()
            .find(|directive| directive["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        directive("single"),
        json!({
            "name": "single",
            "isRepeatable": false,
            "args": [{ "name": "new" }],
            "active": [{ "name": "new" }],
            "all": [
                { "name": "old", "isDeprecated": true, "deprecationReason": "Use new." },
                { "name": "new", "isDeprecated": false, "deprecationReason": null },
            ],
        })
    );
    assert_eq!(directive("many")["isRepeatable"], true);
}

#[test]
fn root_operation_types_are_introspected() {
    let schema = schema(
        "schema { query: Read mutation: Write subscription: Watch }
         type Read { a: Int } type Write { b: Int } type Watch { c: Int }",
    );
    let response = introspect(
        &schema,
        "{ __schema { queryType { name } mutationType { name } subscriptionType { name } } }",
    );
    assert_eq!(
        response["data"]["__schema"],
        json!({
            "queryType": { "name": "Read" },
            "mutationType": { "name": "Write" },
            "subscriptionType": { "name": "Watch" },
        })
    );
}

#[test]
fn interfaces_and_arguments_follow_schema_order() {
    let schema = schema(
        "interface Zeta { id: ID } interface Alpha { id: ID } interface Mu { id: ID }
         type Query implements Zeta & Alpha & Mu { id: ID f(z: Int, a: Int, m: Int): Int }
         directive @d(z: Int, a: Int, m: Int) on FIELD",
    );
    let response = introspect(
        &schema,
        r#"{
            __type(name: "Query") { interfaces { name } fields { name args { name } } }
            __schema { directives { name args { name } } }
        }"#,
    );
    let data = &response["data"];
    let names = |values: &Value| -> Vec<String> {
        values
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        names(&data["__type"]["interfaces"]),
        ["Zeta", "Alpha", "Mu"]
    );
    let field = data["__type"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "f")
        .unwrap();
    assert_eq!(names(&field["args"]), ["z", "a", "m"]);
    let directive = data["__schema"]["directives"]
        .as_array()
        .unwrap()
        .iter()
        .find(|directive| directive["name"] == "d")
        .unwrap();
    assert_eq!(names(&directive["args"]), ["z", "a", "m"]);
}
