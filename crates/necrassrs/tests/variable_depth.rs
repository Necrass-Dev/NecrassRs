//! Deeply nested variable values fail as request errors instead of overflowing the stack.

use necrassrs::{
    Dispatcher, ExecutionOptions, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedValue,
    ResolverError, Schema, Valid,
};
use std::process::Command;

const STACK_BYTES: usize = 2 * 1024 * 1024;
const CHILD_ENV: &str = "NECRASSRS_VARIABLE_DEPTH_CHILD";
const CHILD_MARKER: &str = "VARIABLE_DEPTH_CHILD_RAN";
const SDL: &str = "input Node { next: Node } type Query { visit(node: Node): Int }";
const DOCUMENT: &str = "query ($node: Node) { visit(node: $node) }";

/// Returns how many `Node` objects the resolver received.
struct CountLevels;

impl Dispatcher<()> for CountLevels {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        let mut levels = 0;
        let mut node = arguments.get("node");
        while let Some(JsonValue::Object(object)) = node {
            levels += 1;
            node = object.get("next");
        }
        Ok(ResolvedValue::Json(levels.into()))
    }
}

/// Variables with `$node` set to `levels` nested `Node` objects, built without recursion.
fn variables(levels: usize) -> JsonMap {
    let mut node = JsonValue::Null;
    for _ in 0..levels {
        let mut object = JsonMap::new();
        object.insert("next", node);
        node = JsonValue::Object(object);
    }
    let mut variables = JsonMap::new();
    variables.insert("node", node);
    variables
}

fn execute(levels: usize, variable_depth_limit: usize) -> serde_json::Value {
    let schema: Valid<Schema> = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let request = Request::new(DOCUMENT).with_variables(variables(levels));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let response = runtime.block_on(necrassrs::execute_with_options(
        &schema,
        &request,
        &CountLevels,
        &(),
        ExecutionOptions {
            variable_depth_limit,
            ..ExecutionOptions::default()
        },
    ));
    // Dropping a deep value recurses once per level; this test only measures execution.
    std::mem::forget(request);
    serde_json::to_value(response).unwrap()
}

fn assert_depth_error(response: serde_json::Value, limit: usize) {
    assert!(response.get("data").is_none(), "{response}");
    assert_eq!(
        response["errors"][0]["message"],
        format!("value of variable node is nested more than {limit} levels deep"),
        "{response}"
    );
}

/// Runs `case` in a child process on a fixed 2 MiB thread, the default Tokio worker stack size.
fn run_case(case: &str) {
    if let Ok(selected) = std::env::var(CHILD_ENV) {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn(move || run_child(&selected))
            .unwrap()
            .join()
            .unwrap();
        println!("{CHILD_MARKER}");
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([case, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, case)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(CHILD_MARKER),
        "child for {case} failed with {:?}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_child(case: &str) {
    let default_limit = ExecutionOptions::default().variable_depth_limit;
    match case {
        "deep_variable_is_a_request_error" => {
            assert_depth_error(execute(100_000, default_limit), default_limit)
        }
        "variable_at_default_depth_limit_reaches_the_resolver" => {
            let response = execute(default_limit, default_limit);
            assert_eq!(
                response,
                serde_json::json!({ "data": { "visit": default_limit } }),
                "{response}"
            );
        }
        "variable_depth_limit_is_configurable" => {
            assert_depth_error(execute(3, 2), 2);
            let response = execute(150, 150);
            assert_eq!(
                response,
                serde_json::json!({ "data": { "visit": 150 } }),
                "{response}"
            );
        }
        other => panic!("unknown case {other}"),
    }
}

#[test]
fn deep_variable_is_a_request_error() {
    run_case("deep_variable_is_a_request_error");
}

#[test]
fn variable_at_default_depth_limit_reaches_the_resolver() {
    run_case("variable_at_default_depth_limit_reaches_the_resolver");
}

#[test]
fn variable_depth_limit_is_configurable() {
    run_case("variable_depth_limit_is_configurable");
}
