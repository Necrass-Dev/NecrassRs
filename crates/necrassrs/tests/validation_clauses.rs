use necrassrs::{Dispatcher, FieldCoordinate, JsonMap, Request, ResolvedValue, ResolverError};
use reed_compiler::Schema;

struct NoDispatch;

impl Dispatcher<()> for NoDispatch {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        panic!("invalid requests must fail before application dispatch");
    }
}

#[tokio::test]
async fn executable_validation_errors_precede_dispatch() {
    let schema = Schema::parse_and_validate(
        "type Query { value(required: Int!): Int }",
        "schema.graphql",
    )
    .unwrap();
    let response = serde_json::to_value(
        necrassrs::execute(&schema, &Request::new("{ value }"), &NoDispatch, &()).await,
    )
    .unwrap();

    assert!(response.get("data").is_none(), "{response}");
    let errors = response["errors"].as_array().unwrap();
    assert!(!errors.is_empty(), "{response}");
    assert!(
        errors.iter().any(|error| error["locations"]
            .as_array()
            .is_some_and(|locations| !locations.is_empty())),
        "{response}"
    );
}

/// Returns the arguments it receives, serialized as a JSON string.
struct EchoArguments;

impl Dispatcher<()> for EchoArguments {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        Ok(ResolvedValue::Json(
            serde_json::to_string(arguments).unwrap().into(),
        ))
    }
}

const NESTED_SDL: &str = "input In { req: Int!, opt: Int! = 5 } type Query { inp(v: In): String, all(v: [Int!]): String }";

#[tokio::test]
async fn nested_variable_type_mismatches_precede_dispatch() {
    let schema = Schema::parse_and_validate(NESTED_SDL, "schema.graphql").unwrap();
    for (document, variables) in [
        (
            "query($x: [Int]) { inp(v: {req: $x}) }",
            serde_json::json!({ "x": [1, 2] }),
        ),
        (
            "query($x: Int) { inp(v: {req: $x}) }",
            serde_json::json!({ "x": 1 }),
        ),
        (
            "query($x: [Int!]) { all(v: [$x]) }",
            serde_json::json!({ "x": [1] }),
        ),
    ] {
        let variables: JsonMap = serde_json::from_value(variables).unwrap();
        let request = Request::new(document).with_variables(variables);
        let response =
            serde_json::to_value(necrassrs::execute(&schema, &request, &NoDispatch, &()).await)
                .unwrap();

        assert!(response.get("data").is_none(), "{document}: {response}");
        assert_eq!(
            response["errors"].as_array().map(Vec::len),
            Some(1),
            "{document}: {response}"
        );
    }
}

#[tokio::test]
async fn nested_variable_with_a_field_default_reaches_the_resolver() {
    let schema = Schema::parse_and_validate(NESTED_SDL, "schema.graphql").unwrap();
    let request = Request::new("query($x: Int) { inp(v: {req: 1, opt: $x}) }");
    let response =
        serde_json::to_value(necrassrs::execute(&schema, &request, &EchoArguments, &()).await)
            .unwrap();

    let arguments: serde_json::Value = response["data"]["inp"]
        .as_str()
        .and_then(|arguments| serde_json::from_str(arguments).ok())
        .unwrap_or_else(|| panic!("{response}"));
    assert_eq!(
        arguments,
        serde_json::json!({ "v": { "req": 1, "opt": 5 } }),
        "{response}"
    );
}
