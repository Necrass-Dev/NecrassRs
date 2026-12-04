//! Wide input objects are coerced and validated without rescanning supplied fields.

use futures::executor::block_on;
use necrassrs::{
    Dispatcher, ExecutionOptions, FieldCoordinate, JsonMap, Request, ResolvedValue, ResolverError,
    Schema, Valid, execute_with_options,
};
use serde_json::{Value, json};

struct CountMatches;

impl Dispatcher<()> for CountMatches {
    /// Counts the fields `fN` whose value is `N`, so a misplaced value lowers the count.
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        let arguments = serde_json::to_value(arguments).unwrap();
        let matches = arguments["arg"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(name, value)| {
                value.as_u64().map(|value| format!("f{value}")) == Some(name.to_string())
            })
            .count();
        Ok(ResolvedValue::Json(matches.into()))
    }
}

fn wide_schema(width: usize) -> Valid<Schema> {
    let fields = (0..width)
        .map(|index| format!("f{index}: Int"))
        .collect::<Vec<_>>()
        .join(" ");
    Schema::parse_and_validate(
        format!("input Wide {{ {fields} }} type Query {{ q(arg: Wide): Int }}"),
        "schema.graphql",
    )
    .unwrap()
}

fn timed(schema: &Valid<Schema>, request: Request, width: usize) -> std::time::Duration {
    let options = ExecutionOptions {
        token_limit: usize::MAX,
        ..ExecutionOptions::default()
    };
    let start = std::time::Instant::now();
    let response = block_on(execute_with_options(
        schema,
        &request,
        &CountMatches,
        &(),
        options,
    ));
    let elapsed = start.elapsed();
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({ "data": { "q": width } })
    );
    elapsed
}

/// Supplies fields in reverse schema order so that a linear scan cannot find them early.
fn literal_request(width: usize) -> Request {
    let fields = (0..width)
        .rev()
        .map(|index| format!("f{index}: {index}"))
        .collect::<Vec<_>>()
        .join(" ");
    Request::new(format!("{{ q(arg: {{ {fields} }}) }}"))
}

fn variable_request(width: usize) -> Request {
    let object: serde_json::Map<String, Value> = (0..width)
        .rev()
        .map(|index| (format!("f{index}"), json!(index)))
        .collect();
    let variables: JsonMap = serde_json::from_value(json!({ "v": object })).unwrap();
    Request::new("query($v: Wide) { q(arg: $v) }").with_variables(variables)
}

fn assert_linear(request: impl Fn(usize) -> Request) {
    // The fastest of several runs filters out scheduling noise.
    let elapsed = |width: usize| {
        let schema = wide_schema(width);
        (0..3)
            .map(|_| timed(&schema, request(width), width))
            .min()
            .unwrap()
    };
    let small = elapsed(3_000);
    let large = elapsed(9_000);

    assert!(
        large < small * 5,
        "executing with a 3x wider input object took {large:?} versus {small:?}"
    );
}

#[test]
fn wide_literal_arguments_coerce_in_linear_time() {
    assert_linear(literal_request);
}

#[test]
fn wide_variables_validate_in_linear_time() {
    assert_linear(variable_request);
}
