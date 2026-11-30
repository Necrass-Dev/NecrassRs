//! Input object variable coercion: output shape and allocation work.
//!
//! The counting global allocator applies to the whole test executable, so these
//! tests run in their own executable.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use reed_compiler::response::{serde_json_bytes::json, JsonMap, JsonValue};
use reed_compiler::{request::coerce_variable_values, ExecutableDocument, Schema};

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
