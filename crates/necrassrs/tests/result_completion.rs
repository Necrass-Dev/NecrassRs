//! Result completion in execution: leaf, list, and abstract field results,
//! null propagation through Non-Null positions, and deprecated fields,
//! following CompleteValue and ResolveAbstractType in the GraphQL
//! specification.

use futures::executor::block_on;
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedObject, ResolvedValue,
    ResolverError, Schema, execute,
};
use serde_json::{Value, json};

type Outcome = Result<ResolvedValue<Fixture>, ResolverError>;

/// Resolves every field, on the root and on returned objects, by coordinate.
struct Fixture(Box<dyn Fn(FieldCoordinate<'_>) -> Outcome + Send + Sync>);

struct RootDispatcher;

impl Dispatcher<Fixture> for RootDispatcher {
    async fn resolve<'a>(
        &'a self,
        fixture: &'a Fixture,
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> Outcome {
        (fixture.0)(coordinate)
    }
}

/// An object of the given runtime type.
struct Object(&'static str);

impl ResolvedObject<Fixture> for Object {
    fn type_name(&self) -> &'static str {
        self.0
    }

    fn resolve<'a>(
        &'a self,
        fixture: &'a Fixture,
        coordinate: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> std::pin::Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
        Box::pin(async move { (fixture.0)(coordinate) })
    }
}

fn object(type_name: &'static str) -> ResolvedValue<Fixture> {
    ResolvedValue::Object(Box::new(Object(type_name)))
}

/// The value `Type.field` for any field without a more specific result.
fn coordinate_value(coordinate: FieldCoordinate<'_>) -> ResolvedValue<Fixture> {
    ResolvedValue::Json(format!("{}.{}", coordinate.parent_type, coordinate.field).into())
}

fn run(
    sdl: &str,
    document: &str,
    resolve: impl Fn(FieldCoordinate<'_>) -> Outcome + Send + Sync + 'static,
) -> Value {
    let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
    let request = Request::new(document);
    let fixture = Fixture(Box::new(resolve));
    let response = block_on(execute(&schema, &request, &RootDispatcher, &fixture));
    serde_json::to_value(&response).unwrap()
}

/// Executes `{ value }` against `type Query { value: <field_type> }` where
/// `value` resolves to the JSON `result`.
fn run_value(field_type: &str, result: Value) -> Value {
    run(
        &format!("type Query {{ value: {field_type} }}"),
        "{ value }",
        move |_| Ok(ResolvedValue::Json(result.clone().into())),
    )
}

/// The response for one execution error at `path` on the field `value`
/// selected by `{ value }`, given the resulting `data`.
fn value_error(data: Value, message: &str, path: Value) -> Value {
    json!({
        "data": data,
        "errors": [{
            "message": message,
            "locations": [{ "line": 1, "column": 3 }],
            "path": path,
        }],
    })
}

#[test]
fn leaf_field_resolved_to_an_object_or_list_value_is_an_execution_error() {
    let sdl = "enum Status { OPEN } type Query { value: String required: String! status: Status } type Item { name: String }";
    let resolve: fn(FieldCoordinate<'_>) -> Outcome = |coordinate| {
        Ok(match coordinate.field {
            "value" | "required" => object("Item"),
            _ => ResolvedValue::List(vec![ResolvedValue::Json("OPEN".into())]),
        })
    };

    assert_eq!(
        run(sdl, "{ value }", resolve),
        value_error(
            json!({ "value": null }),
            "Expected field 'value' to return a leaf value.",
            json!(["value"]),
        )
    );
    assert_eq!(
        run(sdl, "{ status }", resolve),
        value_error(
            json!({ "status": null }),
            "Expected field 'status' to return a leaf value.",
            json!(["status"]),
        )
    );
    let response = run(sdl, "{ required }", resolve);
    assert_eq!(response["data"], Value::Null);
    assert_eq!(
        response["errors"],
        json!([{
            "message": "Expected field 'required' to return a leaf value.",
            "locations": [{ "line": 1, "column": 3 }],
            "path": ["required"],
        }])
    );

    let accepted = run(sdl, "{ value status }", |coordinate| {
        Ok(ResolvedValue::Json(match coordinate.field {
            "value" => "Item".into(),
            _ => "OPEN".into(),
        }))
    });
    assert_eq!(
        accepted,
        json!({ "data": { "value": "Item", "status": "OPEN" } })
    );
}

#[test]
fn int_field_resolved_to_a_non_integral_float_is_an_execution_error() {
    assert_eq!(
        run_value("Int", json!(1)),
        json!({ "data": { "value": 1 } })
    );
    for result in [json!(1.2), json!(-0.5)] {
        assert_eq!(
            run_value("Int", result.clone()),
            value_error(
                json!({ "value": null }),
                "Expected field 'value' to return a Int.",
                json!(["value"]),
            ),
            "{result}"
        );
        assert_eq!(
            run_value("Int!", result.clone()),
            value_error(
                Value::Null,
                "Expected field 'value' to return a Int.",
                json!(["value"]),
            ),
            "{result}"
        );
    }
    assert_eq!(
        run_value("[Int]", json!([1, 1.2])),
        value_error(
            json!({ "value": [1, null] }),
            "Expected field 'value' to return a Int.",
            json!(["value", 1]),
        )
    );
}

#[test]
fn nested_list_item_that_is_not_a_list_follows_item_nullability() {
    for field_type in ["[[Int]]", "[[Int]!]", "[[Int]]!", "[[Int]!]!"] {
        assert_eq!(
            run_value(field_type, json!([[1], [], [2, 3]])),
            json!({ "data": { "value": [[1], [], [2, 3]] } }),
            "{field_type}"
        );
    }
    for (field_type, data) in [
        ("[[Int]]", json!({ "value": [[1], null, [3]] })),
        ("[[Int]]!", json!({ "value": [[1], null, [3]] })),
        ("[[Int]!]", json!({ "value": null })),
        ("[[Int]!]!", Value::Null),
    ] {
        assert_eq!(
            run_value(field_type, json!([[1], 2, [3]])),
            value_error(
                data,
                "Expected field 'value' to return a list.",
                json!(["value", 1]),
            ),
            "{field_type}"
        );
    }
}

const INTERFACE_SDL: &str = "
interface Node { id: ID! }
type User implements Node { id: ID! name: String }
type Post implements Node { id: ID! title: String }
type Comment { id: ID! }
type Query { node: Node required: Node! nodes: [Node] }
";

#[test]
fn interface_field_completes_with_the_resolved_runtime_object_type() {
    let response = run(
        INTERFACE_SDL,
        "{ node { __typename id ... on User { name } ... on Post { title } } \
         nodes { __typename id ... on User { name } ... on Post { title } } }",
        |coordinate| {
            Ok(match (coordinate.parent_type, coordinate.field) {
                ("Query", "node") => object("Post"),
                ("Query", "nodes") => ResolvedValue::List(vec![object("User"), object("Post")]),
                _ => coordinate_value(coordinate),
            })
        },
    );

    assert_eq!(
        response,
        json!({
            "data": {
                "node": { "__typename": "Post", "id": "Post.id", "title": "Post.title" },
                "nodes": [
                    { "__typename": "User", "id": "User.id", "name": "User.name" },
                    { "__typename": "Post", "id": "Post.id", "title": "Post.title" },
                ],
            }
        })
    );
}

#[test]
fn interface_field_rejects_a_runtime_type_that_does_not_implement_it() {
    let resolve: fn(FieldCoordinate<'_>) -> Outcome = |coordinate| match coordinate.parent_type {
        "Query" => Ok(object("Comment")),
        parent_type => panic!("fields of {parent_type} must not be resolved"),
    };
    let message = "Runtime Object type 'Comment' is not valid for 'Node'.";

    assert_eq!(
        run(INTERFACE_SDL, "{ node { id } }", resolve),
        json!({
            "data": { "node": null },
            "errors": [{
                "message": message,
                "locations": [{ "line": 1, "column": 3 }],
                "path": ["node"],
            }],
        })
    );
    assert_eq!(
        run(INTERFACE_SDL, "{ required { id } }", resolve),
        json!({
            "data": null,
            "errors": [{
                "message": message,
                "locations": [{ "line": 1, "column": 3 }],
                "path": ["required"],
            }],
        })
    );
}

#[test]
fn deprecated_fields_remain_selectable() {
    let response = run(
        "type Query { old: String @deprecated(reason: \"Use current.\") current: String item: Item } \
         type Item { legacy: String @deprecated }",
        "{ old current item { legacy } }",
        |coordinate| {
            Ok(match coordinate.field {
                "item" => object("Item"),
                _ => coordinate_value(coordinate),
            })
        },
    );

    assert_eq!(
        response,
        json!({
            "data": {
                "old": "Query.old",
                "current": "Query.current",
                "item": { "legacy": "Item.legacy" },
            }
        })
    );
}

#[test]
fn list_field_resolved_to_null_follows_list_nullability() {
    for field_type in ["[Int]", "[Int!]"] {
        assert_eq!(
            run_value(field_type, Value::Null),
            json!({ "data": { "value": null } }),
            "{field_type}"
        );
    }
    for field_type in ["[Int]!", "[Int!]!"] {
        assert_eq!(
            run_value(field_type, Value::Null),
            value_error(
                Value::Null,
                "Cannot return null for non-nullable field 'value'.",
                json!(["value"]),
            ),
            "{field_type}"
        );
    }
}

const CHAIN_SDL: &str = "
type Query { sibling: String root: A strict: A! }
type A { b: B! nullableB: B }
type B { c: C! }
type C { d: String! }
";

/// Resolves `C.d` to null and every object field to the next object.
fn null_leaf(coordinate: FieldCoordinate<'_>) -> Outcome {
    Ok(match coordinate.field {
        "root" | "strict" => object("A"),
        "b" | "nullableB" => object("B"),
        "c" => object("C"),
        "d" => ResolvedValue::Json(JsonValue::Null),
        _ => coordinate_value(coordinate),
    })
}

/// Like `null_leaf`, but the resolver for `C.d` fails.
fn failing_leaf(coordinate: FieldCoordinate<'_>) -> Outcome {
    match coordinate.field {
        "d" => Err(ResolverError::new("d failed.")),
        _ => null_leaf(coordinate),
    }
}

#[test]
fn error_under_several_non_null_object_levels_nulls_the_nearest_nullable_ancestor() {
    let selection = "{ c { d } }";
    for (resolve, message) in [
        (
            null_leaf as fn(FieldCoordinate<'_>) -> Outcome,
            "Cannot return null for non-nullable field 'd'.",
        ),
        (failing_leaf, "d failed."),
    ] {
        for (document, data, path) in [
            (
                format!("{{ sibling root {{ b {selection} }} }}"),
                json!({ "sibling": "Query.sibling", "root": null }),
                json!(["root", "b", "c", "d"]),
            ),
            (
                format!("{{ sibling strict {{ nullableB {selection} }} }}"),
                json!({ "sibling": "Query.sibling", "strict": { "nullableB": null } }),
                json!(["strict", "nullableB", "c", "d"]),
            ),
            (
                format!("{{ sibling strict {{ b {selection} }} }}"),
                Value::Null,
                json!(["strict", "b", "c", "d"]),
            ),
        ] {
            let response = run(CHAIN_SDL, &document, resolve);

            assert_eq!(response["data"], data, "{document}: {message}");
            let errors = response["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1, "{document}: {message}");
            assert_eq!(errors[0]["message"], message);
            assert_eq!(errors[0]["path"], path);
        }
    }
}
