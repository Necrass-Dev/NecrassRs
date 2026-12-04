//! Input object variable coercion: output shape and allocation work.
//!
//! The counting global allocator applies to the whole test executable, so these
//! tests run in their own executable.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use reed_compiler::request::{
    coerce_variable_values, coerce_variable_values_with_limits, input_work, VariableCoercionLimits,
};
use reed_compiler::response::{serde_json_bytes::json, JsonMap, JsonValue};
use reed_compiler::validation::Valid;
use reed_compiler::{ExecutableDocument, Schema};

struct CountingAllocator;

thread_local! {
    static ALLOCATED: Cell<usize> = const { Cell::new(0) };
}

fn record(bytes: usize) {
    // Ignore allocations made while the thread-local is being torn down.
    let _ = ALLOCATED.try_with(|allocated| allocated.set(allocated.get().saturating_add(bytes)));
}

// SAFETY: every method delegates to the system allocator unchanged.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// Bytes allocated on the current thread while `f` runs.
fn allocated_by<T>(f: impl FnOnce() -> T) -> (usize, T) {
    let before = ALLOCATED.with(Cell::get);
    let output = f();
    (ALLOCATED.with(Cell::get) - before, output)
}

#[test]
fn recursive_input_objects_coerce_each_value_once() {
    let schema = Schema::parse_and_validate(
        "input Node { next: Node data: [Int] } type Query { inspect(node: Node): Int }",
        "schema.graphql",
    )
    .unwrap();
    let document = ExecutableDocument::parse_and_validate(
        &schema,
        "query($node: Node) { inspect(node: $node) }",
        "query.graphql",
    )
    .unwrap();
    let operation = document.operations.get(None).unwrap();
    let data = JsonValue::Array(vec![json!(0); 10_000]);

    let coerce = |depth: usize| {
        let mut node = json!({ "data": data.clone() });
        for _ in 0..depth {
            node = json!({ "next": node });
        }
        let variables: JsonMap = [("node".into(), node)].into_iter().collect();
        allocated_by(|| coerce_variable_values(&schema, operation, &variables).unwrap())
    };

    let (shallow, _) = coerce(0);
    let (deep, coerced) = coerce(100);
    let mut node = &coerced["node"];
    for _ in 0..100 {
        node = &node["next"];
    }
    assert_eq!(node["data"], data);
    // Each ancestor adds one small object; copying the descendant list at every
    // level would multiply the work by the depth instead.
    assert!(
        deep < shallow * 2,
        "coercing 100 nested objects allocated {deep} bytes, \
         against {shallow} bytes for the same list without nesting"
    );
}

#[test]
fn input_object_coercion_keeps_supplied_order_and_appends_defaults() {
    let schema = Schema::parse_and_validate(
        r#"input Item { b: Int a: Int = 1 c: String = "x" child: Item }
        type Query { inspect(item: Item): Int }"#,
        "schema.graphql",
    )
    .unwrap();
    let document = ExecutableDocument::parse_and_validate(
        &schema,
        "query($item: Item) { inspect(item: $item) }",
        "query.graphql",
    )
    .unwrap();
    // Parsed like a request body; `json!` would sort the keys.
    let variables: JsonMap =
        serde_json::from_str(r#"{"item": {"child": {"b": 2}, "b": 3}}"#).unwrap();
    let coerced =
        coerce_variable_values(&schema, document.operations.get(None).unwrap(), &variables)
            .unwrap();
    assert_eq!(
        serde_json::to_string(&coerced["item"]).unwrap(),
        r#"{"child":{"b":2,"a":1,"c":"x"},"b":3,"a":1,"c":"x"}"#
    );
}

#[test]
fn input_object_coercion_reports_fields_in_schema_order() {
    let schema = Schema::parse_and_validate(
        "input Pair { a: Int b: Int } type Query { inspect(pair: Pair): Int }",
        "schema.graphql",
    )
    .unwrap();
    let document = ExecutableDocument::parse_and_validate(
        &schema,
        "query($pair: Pair) { inspect(pair: $pair) }",
        "query.graphql",
    )
    .unwrap();
    let variables: JsonMap = [("pair".into(), json!({"b": "x", "a": "y"}))]
        .into_iter()
        .collect();
    let error = coerce_variable_values(&schema, document.operations.get(None).unwrap(), &variables)
        .unwrap_err();
    assert!(
        error.message().to_string().contains("Pair.a"),
        "unexpected error: {}",
        error.message()
    );
}

/// Input types `T0` to `T{levels - 1}`, each with two fields whose default value is
/// `{}`, so `{}` for `T0` coerces to `2^levels` objects.
fn branching_defaults(levels: usize) -> String {
    let mut sdl = String::from("type Query { f(x: T0): Int } input Leaf { value: String }");
    for level in 0..levels {
        let next = if level + 1 == levels {
            "Leaf".to_owned()
        } else {
            format!("T{}", level + 1)
        };
        sdl.push_str(&format!(
            " input T{level} {{ a: {next} = {{}} b: {next} = {{}} }}"
        ));
    }
    sdl
}

/// Input types `T0` to `T{levels - 1}`, each with one field whose default value is
/// `{}`, so `{}` for `T0` coerces to `levels + 1` nested objects.
fn linear_defaults(levels: usize) -> String {
    let mut sdl = String::from("type Query { f(x: T0): Int } input Leaf { value: String }");
    for level in 0..levels {
        let next = if level + 1 == levels {
            "Leaf".to_owned()
        } else {
            format!("T{}", level + 1)
        };
        sdl.push_str(&format!(" input T{level} {{ a: {next} = {{}} }}"));
    }
    sdl
}

fn coerce_with_limits(
    sdl: &str,
    query: &str,
    variables: JsonValue,
    limits: VariableCoercionLimits,
) -> (usize, Result<Valid<JsonMap>, String>) {
    let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
    let document = ExecutableDocument::parse_and_validate(&schema, query, "query.graphql").unwrap();
    let operation = document.operations.get(None).unwrap();
    let variables = variables.as_object().unwrap().clone();
    allocated_by(|| {
        coerce_variable_values_with_limits(&schema, operation, &variables, limits)
            .map_err(|error| error.message().to_string())
    })
}

#[test]
fn branching_defaults_stop_at_the_work_limit() {
    let work_limit = 1 << 20;
    let (allocated, result) = coerce_with_limits(
        &branching_defaults(24),
        "query($v: T0) { f(x: $v) }",
        json!({ "v": {} }),
        VariableCoercionLimits::default().work_limit(work_limit),
    );
    let error = result.unwrap_err();
    assert_eq!(
        error,
        format!("variable values exceed the work limit of {work_limit} at variable v")
    );
    // Filling all 2^25 objects would allocate gigabytes.
    assert!(
        allocated < 2 * work_limit,
        "allocated {allocated} bytes for a work limit of {work_limit}"
    );
}

#[test]
fn variable_definition_defaults_are_limited() {
    let (_, result) = coerce_with_limits(
        &branching_defaults(24),
        "query($v: T0 = {}) { f(x: $v) }",
        json!({}),
        VariableCoercionLimits::default().work_limit(1 << 20),
    );
    assert!(result.unwrap_err().contains("work limit"));
}

#[test]
fn defaults_count_toward_the_depth_limit() {
    let coerce = |levels: usize, depth_limit: usize| {
        coerce_with_limits(
            &linear_defaults(levels),
            "query($v: T0) { f(x: $v) }",
            json!({ "v": {} }),
            VariableCoercionLimits::default().depth_limit(depth_limit),
        )
        .1
    };

    // `levels` input objects plus the innermost `Leaf` object.
    let coerced = coerce(4, 5).unwrap();
    assert_eq!(coerced["v"], json!({ "a": { "a": { "a": { "a": {} } } } }));
    assert_eq!(
        coerce(5, 5).unwrap_err(),
        "value of variable v is nested more than 5 levels deep"
    );
    // A chain far deeper than the call stack allows stops at the default limit.
    assert_eq!(
        coerce(4096, 128).unwrap_err(),
        "value of variable v is nested more than 128 levels deep"
    );
}

#[test]
fn work_limit_admits_exactly_the_work_of_the_coerced_values() {
    let sdl = r#"
        scalar JSON
        enum Color { RED }
        input Leaf { s: String = "abc" n: Int = 1 c: Color = RED j: JSON = { k: [1] } }
        input Root { leaf: Leaf = {} list: [Leaf] = [{}, { s: "z" }] id: ID }
        type Query { f(x: Root): Int }
    "#;
    let query = "query($v: Root) { f(x: $v) }";
    let variables = json!({ "v": { "id": 7.0, "list": [{ "s": null }] } });
    let (_, coerced) = coerce_with_limits(
        sdl,
        query,
        variables.clone(),
        VariableCoercionLimits::default(),
    );
    let work = input_work::value(&coerced.unwrap()["v"]);

    let (_, exact) = coerce_with_limits(
        sdl,
        query,
        variables.clone(),
        VariableCoercionLimits::default().work_limit(work),
    );
    exact.unwrap();
    let (_, short) = coerce_with_limits(
        sdl,
        query,
        variables,
        VariableCoercionLimits::default().work_limit(work - 1),
    );
    assert!(short.unwrap_err().contains("work limit"));
}

#[test]
fn rejected_objects_do_not_allocate_their_fields() {
    let fields: String = (0..2_000).map(|index| format!(" f{index}: Int")).collect();
    let sdl = format!("input Wide {{{fields} }} type Query {{ f(x: Wide): Int }}");
    let value: JsonMap = (0..2_000)
        .map(|index| (format!("f{index}").into(), JsonValue::Null))
        .collect();
    let (allocated, result) = coerce_with_limits(
        &sdl,
        "query($v: Wide) { f(x: $v) }",
        json!({ "v": value }),
        VariableCoercionLimits::default().work_limit(input_work::CONTAINER),
    );

    assert!(result.unwrap_err().contains("work limit"));
    // Checking the depth of the supplied value takes about 32 KB; a placeholder
    // map for the 2,000 supplied fields would add about 300 KB more.
    assert!(allocated < 64 * 1024, "allocated {allocated} bytes");
}
