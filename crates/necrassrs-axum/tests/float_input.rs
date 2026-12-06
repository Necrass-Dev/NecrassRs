//! Float variables in an HTTP request body reach resolvers as the nearest double.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request as HttpRequest, StatusCode, header},
    routing::post,
};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, ResolvedValue, ResolverError,
    ScalarLiteralMap, Schema, SourceStream, Valid, execute,
};
use necrassrs_axum::{GraphQLRequest, GraphQLResponse};
use tower::ServiceExt;

#[derive(Default)]
struct Recorder {
    arguments: Mutex<Vec<JsonValue>>,
}

impl Dispatcher<()> for Recorder {
    async fn resolve<'a>(
        &'a self,
        _: &'a (),
        _: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        let value = arguments.get("x").cloned().unwrap_or(JsonValue::Null);
        self.arguments.lock().unwrap().push(value);
        Ok(ResolvedValue::Json(JsonValue::Null))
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

struct AppState {
    schema: Valid<Schema>,
    recorder: Recorder,
}

async fn graphql(
    State(state): State<Arc<AppState>>,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    GraphQLResponse(execute(&state.schema, &request, &state.recorder, &()).await)
}

/// Posts `{ f(x: $v) }` with the variable written as the JSON text `value`.
async fn post_variable(value: &str) -> (StatusCode, Vec<JsonValue>) {
    let state = Arc::new(AppState {
        schema: Schema::parse_and_validate("type Query { f(x: Float): Float }", "schema.graphql")
            .unwrap(),
        recorder: Recorder::default(),
    });
    let app = Router::new()
        .route("/graphql", post(graphql))
        .with_state(state.clone());
    let body =
        format!(r#"{{"query":"query($v: Float) {{ f(x: $v) }}","variables":{{"v":{value}}}}}"#);
    let request = HttpRequest::builder()
        .method("POST")
        .uri("/graphql")
        .header(header::ACCEPT, "application/json")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let status = app.oneshot(request).await.unwrap().status();
    let arguments = state.recorder.arguments.lock().unwrap().clone();
    (status, arguments)
}

#[tokio::test]
async fn float_variables_in_a_request_body_arrive_as_the_nearest_double() {
    let cases: &[(&str, f64)] = &[
        ("9007199254740991.0", 9007199254740991.0),
        ("123456789012345.67", 123456789012345.67),
        ("9007199254740993.0", 9007199254740992.0),
        ("9007199254740992", 9007199254740992.0),
        ("18446744073709551615", u64::MAX as f64),
        ("0.1", 0.1),
    ];
    for &(text, expected) in cases {
        let (status, arguments) = post_variable(text).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(arguments.len(), 1, "{text}");
        assert_eq!(
            arguments[0].as_f64().map(f64::to_bits),
            Some(expected.to_bits()),
            "{text} arrived as {}",
            arguments[0]
        );
    }
}
