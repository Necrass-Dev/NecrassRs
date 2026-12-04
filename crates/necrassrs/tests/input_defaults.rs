//! Input object defaults that expand small request values are bounded by the
//! argument work and depth limits.
//!
//! The counting global allocator applies to the whole test executable, so these
//! tests run in their own executable.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use futures::executor::block_on;
use necrassrs::{
    Dispatcher, ExecutionOptions, FieldCoordinate, JsonMap, Request, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceStream, execute_with_options,
};
use serde_json::{Value, json};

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

struct TestDispatcher;

impl Dispatcher<()> for TestDispatcher {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        _: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        Ok(ResolvedValue::Json(0.into()))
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
        unreachable!("no subscriptions")
    }
}

/// Input types `T0` to `T{levels - 1}` whose fields all default to `{}`, `width`
/// fields per type, ending in `Leaf`. `{}` for `T0` coerces to `width^levels` leaves.
fn defaults(levels: usize, width: usize, argument_default: bool) -> String {
    let argument = if argument_default { "T0 = {}" } else { "T0" };
    let mut sdl = format!(
        "type Query {{ f(x: {argument}): Int }} input Leaf {{ value: String }} input N {{ n: N }}"
    );
    for level in 0..levels {
        let next = if level + 1 == levels {
            "Leaf".to_owned()
        } else {
            format!("T{}", level + 1)
        };
        let fields: String = (0..width)
            .map(|field| format!(" f{field}: {next} = {{}}"))
            .collect();
        sdl.push_str(&format!(" input T{level} {{{fields} }}"));
    }
    sdl
}

fn execute(sdl: &str, request: Request, options: ExecutionOptions) -> (usize, Value) {
    let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
    let before = ALLOCATED.with(Cell::get);
    let response = block_on(execute_with_options(
        &schema,
        &request,
        &TestDispatcher,
        &(),
        options,
    ));
    let allocated = ALLOCATED.with(Cell::get) - before;
    (allocated, serde_json::to_value(response).unwrap())
}

fn work_limit(argument_work_limit: usize) -> ExecutionOptions {
    ExecutionOptions {
        argument_work_limit,
        ..Default::default()
    }
}

fn variables(value: Value) -> JsonMap {
    serde_json::from_value(value).unwrap()
}

fn first_error(response: &Value) -> &str {
    response["errors"][0]["message"].as_str().unwrap()
}

const LIMIT: usize = 1 << 20;

#[test]
fn literal_defaults_stop_at_the_argument_work_limit() {
    let (allocated, response) = execute(
        &defaults(24, 2, false),
        Request::new("{ f(x: {}) }"),
        work_limit(LIMIT),
    );

    assert_eq!(response["data"], json!({ "f": null }), "{response}");
    assert!(
        first_error(&response).starts_with("Argument work limit exceeded: resolving 'f'"),
        "{response}"
    );
    // Filling all 2^25 objects would allocate gigabytes.
    assert!(allocated < 4 * LIMIT, "allocated {allocated} bytes");
}

#[test]
fn argument_defaults_stop_at_the_argument_work_limit() {
    let (allocated, response) = execute(
        &defaults(24, 2, true),
        Request::new("{ f }"),
        work_limit(LIMIT),
    );

    assert_eq!(response["data"], json!({ "f": null }), "{response}");
    assert!(
        first_error(&response).starts_with("Argument work limit exceeded"),
        "{response}"
    );
    assert!(allocated < 4 * LIMIT, "allocated {allocated} bytes");
}

#[test]
fn list_defaults_stop_at_the_argument_work_limit() {
    let sdl = "type Query { f(x: A): Int } input Leaf { value: String }
        input A { f: [B!] = [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}] }
        input B { f: [C!] = [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}] }
        input C { f: [D!] = [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}] }
        input D { f: [Leaf!] = [{}, {}, {}, {}, {}, {}, {}, {}, {}, {}] }";
    let (allocated, response) = execute(sdl, Request::new("{ f(x: {}) }"), work_limit(LIMIT));

    assert!(
        first_error(&response).starts_with("Argument work limit exceeded"),
        "{response}"
    );
    assert!(allocated < 4 * LIMIT, "allocated {allocated} bytes");
}

#[test]
fn variable_defaults_are_limited_before_execution() {
    for (document, values) in [
        ("query($v: T0) { f(x: $v) }", json!({ "v": {} })),
        ("query($v: T0 = {}) { f(x: $v) }", json!({})),
    ] {
        let (allocated, response) = execute(
            &defaults(24, 2, false),
            Request::new(document).with_variables(variables(values)),
            work_limit(LIMIT),
        );

        assert!(response.get("data").is_none(), "{response}");
        assert_eq!(
            first_error(&response),
            format!("variable values exceed the work limit of {LIMIT} at variable v")
        );
        assert!(allocated < 4 * LIMIT, "allocated {allocated} bytes");
    }
}

#[test]
fn aliases_do_not_repeat_abandoned_default_expansion() {
    let aliases = 500;
    let fields = (0..aliases)
        .map(|index| format!("a{index}: f(x: {{}})"))
        .collect::<Vec<_>>()
        .join(" ");
    let (allocated, response) = execute(
        &defaults(24, 2, false),
        Request::new(format!("{{ {fields} }}")),
        work_limit(LIMIT),
    );

    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), aliases, "{response}");
    // Each alias expanding the defaults up to the limit again would allocate
    // hundreds of times the limit.
    assert!(allocated < 8 * LIMIT, "allocated {allocated} bytes");
}

#[test]
fn defaults_count_toward_the_depth_limit() {
    let depth_error = "input value is nested more than 128 levels deep";
    // `levels` input objects plus the innermost `Leaf` object.
    let (_, response) = execute(
        &defaults(127, 1, false),
        Request::new("{ f(x: {}) }"),
        ExecutionOptions::default(),
    );
    assert_eq!(response, json!({ "data": { "f": 0 } }));

    let (_, response) = execute(
        &defaults(128, 1, false),
        Request::new("{ f(x: {}) }"),
        ExecutionOptions::default(),
    );
    assert_eq!(response["data"], json!({ "f": null }), "{response}");
    assert_eq!(first_error(&response), depth_error);
}

#[test]
fn deep_default_chains_fail_without_exhausting_a_small_stack() {
    // Tokio worker threads have 2 MiB stacks. Before the depth limit applied to
    // defaults, a chain of about 2,000 types aborted the process here.
    let response = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(|| {
            let sdl = defaults(4096, 1, true);
            [
                execute(&sdl, Request::new("{ f }"), ExecutionOptions::default()).1,
                execute(
                    &sdl,
                    Request::new("{ f(x: {}) }"),
                    ExecutionOptions::default(),
                )
                .1,
                execute(
                    &sdl,
                    Request::new("query($v: T0) { f(x: $v) }")
                        .with_variables(variables(json!({ "v": {} }))),
                    ExecutionOptions::default(),
                )
                .1,
            ]
        })
        .unwrap()
        .join()
        .unwrap();

    assert_eq!(
        first_error(&response[0]),
        "input value is nested more than 128 levels deep"
    );
    assert_eq!(
        first_error(&response[1]),
        "input value is nested more than 128 levels deep"
    );
    assert_eq!(
        first_error(&response[2]),
        "value of variable v is nested more than 128 levels deep"
    );
}

#[test]
fn variables_count_toward_the_depth_of_enclosing_literals() {
    let mut value = Value::Null;
    for _ in 0..128 {
        value = json!({ "n": value });
    }
    let request = |document: &str| {
        Request::new(document).with_variables(variables(json!({ "v": value.clone() })))
    };
    let sdl = "type Query { f(x: N): Int } input N { n: N }";

    let (_, response) = execute(
        sdl,
        request("query($v: N) { f(x: $v) }"),
        ExecutionOptions::default(),
    );
    assert_eq!(response, json!({ "data": { "f": 0 } }));

    let (_, response) = execute(
        sdl,
        request("query($v: N) { f(x: { n: $v }) }"),
        ExecutionOptions::default(),
    );
    assert_eq!(response["data"], json!({ "f": null }), "{response}");
    assert_eq!(
        first_error(&response),
        "input value is nested more than 128 levels deep"
    );
}

/// `T0` fills a two-branch default chain of `levels` levels, then a linear chain
/// nested deeper than the default depth limit, so coercing `{}` builds the first
/// expansion before it fails with a depth error.
fn late_depth_error(levels: usize) -> String {
    let mut sdl = String::from(
        "type Query { f(x: T0): Int } input Leaf { value: String } \
         input T0 { a: B0 = {} z: D0 = {} }",
    );
    for level in 0..levels {
        let next = if level + 1 == levels {
            "Leaf".to_owned()
        } else {
            format!("B{}", level + 1)
        };
        sdl.push_str(&format!(
            " input B{level} {{ a: {next} = {{}} b: {next} = {{}} }}"
        ));
    }
    for level in 0..200 {
        let next = if level + 1 == 200 {
            "Leaf".to_owned()
        } else {
            format!("D{}", level + 1)
        };
        sdl.push_str(&format!(" input D{level} {{ a: {next} = {{}} }}"));
    }
    sdl
}

#[test]
fn work_before_a_failed_coercion_stays_charged() {
    let aliases = 500;
    let fields = (0..aliases)
        .map(|index| format!("a{index}: f(x: {{}})"))
        .collect::<Vec<_>>()
        .join(" ");
    let (allocated, response) = execute(
        &late_depth_error(10),
        Request::new(format!("{{ {fields} }}")),
        work_limit(LIMIT),
    );

    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), aliases, "{response}");
    assert_eq!(
        errors[0]["message"],
        "input value is nested more than 128 levels deep"
    );
    // Each alias expanding the first branch again would allocate hundreds of
    // times the limit.
    assert!(allocated < 8 * LIMIT, "allocated {allocated} bytes");
}

#[test]
fn arguments_rejected_before_any_work_leave_the_budget_unchanged() {
    let sdl = "type Query { f(x: L): Int g(n: Int): Int } input L { v: String }";
    // An empty input object costs 320 and an Int 256.
    let (_, response) = execute(
        sdl,
        Request::new("{ a: f(x: {}) b: g(n: 1) }"),
        work_limit(300),
    );

    assert_eq!(response["data"], json!({ "a": null, "b": 0 }), "{response}");
    assert!(first_error(&response).starts_with("Argument work limit exceeded"));
}
