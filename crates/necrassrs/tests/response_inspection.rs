use futures_util::stream;
use necrassrs::{
    Dispatcher, FieldCoordinate, GraphQLError, JsonMap, JsonValue, Request, ResolvedValue,
    ResolverError, Response, ScalarLiteralMap, Schema, SourceEvent, SourceStream, execute,
    subscribe,
};

struct TestDispatcher;

impl Dispatcher<()> for TestDispatcher {
    fn resolve<'a>(
        &'a self,
        _context: &'a (),
        field: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> impl Future<Output = Result<ResolvedValue<()>, ResolverError>> + Send + 'a {
        let name = field.field;
        async move {
            match name {
                "hello" => Ok(ResolvedValue::Json(JsonValue::from("world"))),
                "fail" => Err(ResolverError::new("boom")),
                _ => Ok(ResolvedValue::Json(JsonValue::Null)),
            }
        }
    }

    fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        _context: &'stream (),
        field: FieldCoordinate<'call>,
        _arguments: &'call JsonMap,
        _argument_literals: &'call ScalarLiteralMap,
    ) -> impl Future<Output = Result<SourceStream<'stream, ResolvedValue<()>>, ResolverError>>
    + Send
    + 'call
    where
        'stream: 'call,
    {
        let name = field.field;
        async move {
            match name {
                "ticks" => {
                    let events = SourceStream::from_stream(stream::iter([SourceEvent::Value(
                        ResolvedValue::Json(JsonValue::from(1)),
                    )]));
                    Ok(events)
                }
                _ => Err(ResolverError::new("unknown subscription")),
            }
        }
    }
}

fn test_schema() -> necrassrs::Valid<Schema> {
    Schema::parse_and_validate(
        "type Query { hello: String! fail: String } type Subscription { ticks: Int! }",
        "schema.graphql",
    )
    .unwrap()
}

#[tokio::test]
async fn execution_response_exposes_errors_and_concise_debug() {
    let schema = test_schema();
    let ok = execute(&schema, &Request::new("{ hello }"), &TestDispatcher, &()).await;
    assert!(!ok.has_errors(), "unexpected errors: {ok:?}");
    assert!(ok.errors().is_empty());
    let ok_debug = format!("{ok:?}");
    assert!(ok_debug.starts_with("Response {"), "got: {ok_debug}");
    assert!(ok_debug.contains("data:"), "got: {ok_debug}");
    assert!(ok_debug.contains("errors: []"), "got: {ok_debug}");
    assert!(!ok_debug.contains("ExecutionResponse"), "got: {ok_debug}");
    assert!(!ok_debug.contains("ResponseKind"), "got: {ok_debug}");

    let failed = execute(&schema, &Request::new("{ fail }"), &TestDispatcher, &()).await;
    assert!(failed.is_execution_error());
    assert!(failed.has_errors());
    assert_eq!(failed.errors().len(), 1);
    assert_eq!(failed.errors()[0].message, "boom");
}

#[tokio::test]
async fn request_error_response_exposes_errors_and_omits_internal_flags_in_debug() {
    let schema = test_schema();
    let invalid = execute(
        &schema,
        &Request::new("{ unknownField }"),
        &TestDispatcher,
        &(),
    )
    .await;
    assert!(invalid.is_request_error());
    assert!(invalid.has_errors());
    assert_eq!(invalid.errors().len(), 1);
    assert!(invalid.errors()[0].message.contains("unknownField"));

    let debug = format!("{invalid:?}");
    assert!(debug.starts_with("Response {"), "got: {debug}");
    assert!(debug.contains("errors:"), "got: {debug}");
    assert!(!debug.contains("data:"), "got: {debug}");
    assert!(!debug.contains("syntax_error"), "got: {debug}");
    assert!(!debug.contains("response_stream_required"), "got: {debug}");
    assert!(!debug.contains("mutation_not_allowed"), "got: {debug}");
    assert!(!debug.contains("RequestError"), "got: {debug}");
}

#[test]
fn empty_request_errors_keeps_has_errors_consistent_with_request_error_classification() {
    let response = Response::request_errors(Vec::<GraphQLError>::new());
    assert!(response.is_request_error());
    assert!(response.has_errors());
    assert!(response.errors().is_empty());
}

#[tokio::test]
async fn subscribe_result_supports_expect_and_unwrap_err_via_response_debug() {
    use futures_util::StreamExt;

    let schema = test_schema();
    let request = Request::new("subscription { ticks }");
    let mut stream = subscribe(&schema, &request, &TestDispatcher, &())
        .await
        .expect("subscription should start");

    let first = stream.next().await.expect("expected first event");
    let first = first.expect("expected successful event response");
    assert!(!first.has_errors(), "unexpected event error: {first:?}");

    let err = subscribe(&schema, &Request::new("{ hello }"), &TestDispatcher, &())
        .await
        .err()
        .expect("non-subscription operation should fail");
    assert!(err.is_request_error());
    assert!(err.has_errors());
    assert!(!err.errors().is_empty());
}
