use std::sync::atomic::{AtomicUsize, Ordering};

use actix_web::{
    App, Error, HttpRequest,
    body::MessageBody,
    dev::{ServiceFactory, ServiceRequest, ServiceResponse},
    http::{Method, StatusCode, header, header::HeaderMap},
    test, web,
};
use necrassrs::{
    Dispatcher, ExecutionOptions, FieldCoordinate, JsonMap, JsonValue, ResolvedValue,
    ResolverError, ScalarLiteralMap, Schema, SourceStream, Valid, execute_with_options,
};
use necrassrs_actix::{GraphQLRequest, GraphQLResponse, graphiql_html};
use serde_json::{Value, json};

struct AppState {
    schema: Valid<Schema>,
    dispatcher: GreetingDispatcher,
    options: ExecutionOptions,
}

#[derive(Default)]
struct GreetingDispatcher {
    barrier: Option<tokio::sync::Barrier>,
    calls: AtomicUsize,
    sources: AtomicUsize,
}

struct Context {
    prefix: String,
}

impl Dispatcher<Context> for GreetingDispatcher {
    async fn resolve<'a>(
        &'a self,
        context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<Context>, ResolverError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(matches!(coordinate.field, "hello" | "nullableHello"));
        let name = arguments.get("name").and_then(JsonValue::as_str).unwrap();

        if let Some(barrier) = &self.barrier {
            barrier.wait().await;
        }

        if name == "Unknown" {
            return Err(ResolverError::new("User \"Unknown\" was not found.")
                .with_extension("code", "USER_NOT_FOUND"));
        }

        Ok(ResolvedValue::Json(
            format!("{}, {name}", context.prefix).into(),
        ))
    }

    async fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        _: &'stream Context,
        _: FieldCoordinate<'call>,
        _: &'call JsonMap,
        _: &'call ScalarLiteralMap,
    ) -> Result<SourceStream<'stream, ResolvedValue<Context>>, ResolverError>
    where
        'stream: 'call,
    {
        self.sources.fetch_add(1, Ordering::SeqCst);
        Err(ResolverError::new("Source creation must not be reached"))
    }
}

async fn graphql(
    state: web::Data<AppState>,
    http_request: HttpRequest,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    let context = Context {
        prefix: http_request
            .headers()
            .get("x-prefix")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("Hello")
            .to_owned(),
    };
    GraphQLResponse(
        execute_with_options(
            &state.schema,
            &request,
            &state.dispatcher,
            &context,
            state.options,
        )
        .await,
    )
}

// Initialize with `let app = test::init_service(app()).await;` in an
// `#[actix_web::test]` function. The builder also accepts additional UI routes.
fn app() -> App<
    impl ServiceFactory<
        ServiceRequest,
        Config = (),
        Response = ServiceResponse,
        Error = Error,
        InitError = (),
    >,
> {
    app_at("/graphql")
}

fn app_at(
    endpoint: &str,
) -> App<
    impl ServiceFactory<
        ServiceRequest,
        Config = (),
        Response = ServiceResponse,
        Error = Error,
        InitError = (),
    >,
> {
    // Data supplies shared state to handlers without an additional Arc wrapper.
    App::new()
        .app_data(web::Data::new(app_state()))
        .service(web::resource(endpoint).route(web::post().to(graphql)))
}

fn app_state() -> AppState {
    let schema = Schema::parse_and_validate(
        "type Query { hello(name: String!): String! nullableHello(name: String!): String }",
        "schema.graphql",
    )
    .unwrap();

    AppState {
        schema,
        dispatcher: GreetingDispatcher::default(),
        options: ExecutionOptions::default(),
    }
}

// Add any extra headers to this builder, then pass `.to_request()` to
// `test::call_service(&app, request).await` and inspect with `response_parts`.
fn request(
    method: &str,
    content_type: Option<&str>,
    prefix: Option<&str>,
    body: impl Into<web::Bytes>,
) -> test::TestRequest {
    request_at("/graphql", method, content_type, prefix, body)
}

fn request_at(
    endpoint: &str,
    method: &str,
    content_type: Option<&str>,
    prefix: Option<&str>,
    body: impl Into<web::Bytes>,
) -> test::TestRequest {
    let mut request = test::TestRequest::default()
        .uri(endpoint)
        .method(Method::from_bytes(method.as_bytes()).unwrap())
        .insert_header((header::ACCEPT, "application/json"));
    if let Some(content_type) = content_type {
        request = request.insert_header((header::CONTENT_TYPE, content_type));
    }
    if let Some(prefix) = prefix {
        request = request.insert_header(("x-prefix", prefix));
    }
    request.set_payload(body)
}

async fn response_parts<B: MessageBody>(
    response: ServiceResponse<B>,
) -> (StatusCode, Option<String>, Value) {
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = test::read_body(response).await;
    // Match the Axum fixture for non-JSON framework rejection responses.
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_type, body)
}

#[actix_web::test]
async fn extracts_operation_variables_and_per_request_context() {
    let app = test::init_service(app()).await;
    let body = json!({
        "query": "query First { hello(name: \"Skip\") } query Second($name: String!) { hello(name: $name) }",
        "operationName": "Second",
        "variables": { "name": "Sheri" }
    })
    .to_string();

    let req = request("POST", Some("application/json"), Some("Hi"), body.clone()).to_request();
    let response = test::call_service(&app, req).await;
    let (status, media_type, response_body) = response_parts(response).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(media_type.as_deref(), Some("application/json"));
    assert_eq!(response_body, json!({ "data": { "hello": "Hi, Sheri" } }));

    let req = request("POST", Some("application/json"), None, body).to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response_body,
        json!({ "data": { "hello": "Hello, Sheri" } })
    );
}

#[actix_web::test]
async fn overlapping_requests_keep_their_context_values() {
    let mut state = app_state();
    state.dispatcher.barrier = Some(tokio::sync::Barrier::new(2));
    let app = test::init_service(app().app_data(web::Data::new(state))).await;
    let body = json!({ "query": "{ hello(name: \"Sheri\") }" }).to_string();
    let first = request("POST", Some("application/json"), Some("Hi"), body.clone()).to_request();
    let second = request("POST", Some("application/json"), Some("Hello"), body).to_request();

    // Neither resolver can finish until both requests reach execution.
    let (first, second) = actix_web::rt::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            test::call_service(&app, first),
            test::call_service(&app, second),
        )
    })
    .await
    .expect("both requests must reach the resolver barrier");

    for (response, greeting) in [(first, "Hi, Sheri"), (second, "Hello, Sheri")] {
        let (status, _, body) = response_parts(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "data": { "hello": greeting } }));
    }
}

#[actix_web::test]
async fn disabled_introspection_preserves_queries_and_typename() {
    let mut state = app_state();
    state.options.introspection = false;
    let app = test::init_service(app().app_data(web::Data::new(state))).await;

    for query in [
        "{ __schema { queryType { name } } }",
        "{ __type(name: \"Query\") { name } }",
    ] {
        let req = request(
            "POST",
            Some("application/json"),
            None,
            json!({ "query": query }).to_string(),
        )
        .to_request();
        let (status, media_type, body) = response_parts(test::call_service(&app, req).await).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            media_type.as_deref(),
            Some("application/graphql-response+json")
        );
        assert!(body.get("data").is_none());
        assert!(
            body["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
        );
    }

    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ hello(name: \"Sheri\") __typename }" }).to_string(),
    )
    .to_request();
    let (status, _, body) = response_parts(test::call_service(&app, req).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({ "data": { "hello": "Hello, Sheri", "__typename": "Query" } })
    );
}

#[actix_web::test]
async fn distinguishes_request_and_execution_errors_and_recovers() {
    let app = test::init_service(app()).await;

    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ hello(name: 3) }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    // Existing Axum baseline; align this status with issue #18's HTTP contract.
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(response_body.get("data").is_none());
    assert!(response_body.get("errors").is_some());

    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ alias: hello(name: \"Unknown\") }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    assert_eq!(status.as_u16(), 294);
    assert_eq!(response_body["data"], Value::Null);
    assert_eq!(
        response_body["errors"][0]["message"],
        "User \"Unknown\" was not found."
    );
    assert_eq!(response_body["errors"][0]["path"], json!(["alias"]));
    assert_eq!(
        response_body["errors"][0]["extensions"]["code"],
        "USER_NOT_FOUND"
    );

    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ hello(name: \"Sheri\") }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response_body,
        json!({ "data": { "hello": "Hello, Sheri" } })
    );
}

#[actix_web::test]
async fn route_only_accepts_post() {
    // This checks the fixture's route configuration, not adapter-wide GET support.
    let app = test::init_service(app()).await;
    let req = request("GET", None, None, "").to_request();
    let response = test::call_service(&app, req).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers().get(header::ALLOW).unwrap(), "POST");
}

#[actix_web::test]
async fn schema_discovery_and_queries_share_the_existing_graphql_endpoint() {
    let app = test::init_service(app()).await;
    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ __schema { queryType { name } } }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response_body,
        json!({ "data": { "__schema": { "queryType": { "name": "Query" } } } })
    );

    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ hello(name: \"Sheri\") }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response_body,
        json!({ "data": { "hello": "Hello, Sheri" } })
    );
}

#[actix_web::test]
async fn built_in_graphiql_uses_the_application_route_and_configured_endpoint() {
    // The helper is built in; the application owns its UI route. The maintained
    // consumer example must register it by default, independently of this fixture.
    let without_ui = test::init_service(app_at("/api/graphql")).await;
    let req = test::TestRequest::get().uri("/graphiql").to_request();
    let response = test::call_service(&without_ui, req).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let app = test::init_service(app_at("/api/graphql").route(
        "/graphiql",
        web::get().to(|| async { graphiql_html("/api/graphql") }),
    ))
    .await;
    let req = test::TestRequest::get().uri("/graphiql").to_request();
    let page = test::call_service(&app, req).await;

    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(
        page.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    let html = test::read_body(page).await;
    let html = std::str::from_utf8(&html).unwrap();
    assert!(html.contains("data-endpoint=\"/api/graphql\""));
    assert!(html.contains("rel=\"stylesheet\""));
    assert!(html.contains("type=\"module\""));
    assert!(html.contains("createGraphiQLFetcher({ url: element.dataset.endpoint })"));

    for (query, expected) in [
        (
            "{ __schema { queryType { name } } }",
            json!({ "data": { "__schema": { "queryType": { "name": "Query" } } } }),
        ),
        (
            "{ hello(name: \"Sheri\") }",
            json!({ "data": { "hello": "Hello, Sheri" } }),
        ),
    ] {
        let req = request_at(
            "/api/graphql",
            "POST",
            Some("application/json"),
            None,
            json!({ "query": query }).to_string(),
        )
        .to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, response_body) = response_parts(response).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(response_body, expected);
    }
}

// HTTP acceptance cases informed by graphql-over-http revision 3903e680.
// These do not establish complete conformance or a policy for missing Accept.
#[actix_web::test]
async fn graphql_syntax_errors_return_400_without_data() {
    let app = test::init_service(app()).await;
    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(response_body.get("data").is_none());
    assert!(
        response_body["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
    );
}

#[actix_web::test]
async fn validation_operation_selection_and_variable_errors_return_422() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for body in [
        json!({ "query": "{ missing }" }),
        json!({ "query": "query A { hello(name: \"Sheri\") } query B { hello(name: \"Sheri\") }" }),
        json!({ "query": "query A { hello(name: \"Sheri\") }", "operationName": "Missing" }),
        json!({ "query": "query($name: String!) { hello(name: $name) }", "variables": {} }),
        json!({ "query": "query($name: String!) { hello(name: $name) }", "variables": { "name": null } }),
        json!({ "query": "query($name: String!) { hello(name: $name) }", "variables": { "name": 3 } }),
    ] {
        let req = request("POST", Some("application/json"), None, body.to_string()).to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, response_body) = response_parts(response).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(response_body.get("data").is_none(), "{body}");
        assert!(
            response_body["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty()),
            "{body}"
        );
    }
    // Neither an undetermined operation nor failed variable coercion reaches a resolver.
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}

#[actix_web::test]
async fn partial_execution_errors_return_294() {
    let app = test::init_service(app()).await;
    let body = json!({
        "query": "{ ok: hello(name: \"Sheri\") failed: nullableHello(name: \"Unknown\") }"
    })
    .to_string();
    let req = request("POST", Some("application/json"), None, body).to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, response_body) = response_parts(response).await;
    assert_eq!(status.as_u16(), 294);
    assert_eq!(
        response_body["data"],
        json!({ "ok": "Hello, Sheri", "failed": null })
    );
    assert_eq!(response_body["errors"].as_array().unwrap().len(), 1);
    assert_eq!(response_body["errors"][0]["path"], json!(["failed"]));
    assert_eq!(
        response_body["errors"][0]["extensions"]["code"],
        "USER_NOT_FOUND"
    );
}

#[actix_web::test]
async fn negotiates_graphql_response_media_type() {
    let app = test::init_service(app()).await;
    for (accept, expected) in [
        (
            "application/graphql-response+json",
            "application/graphql-response+json",
        ),
        (
            "application/json;q=0.5, application/graphql-response+json;q=1",
            "application/graphql-response+json",
        ),
        (
            "application/graphql-response+json;q=0.5, application/json;q=1",
            "application/json",
        ),
        (
            "application/graphql-response+json;q=0, application/json",
            "application/json",
        ),
    ] {
        let req = request(
            "POST",
            Some("application/json"),
            None,
            json!({ "query": "{ hello(name: \"Sheri\") }" }).to_string(),
        )
        .insert_header((header::ACCEPT, accept))
        .to_request();
        let response = test::call_service(&app, req).await;
        let (status, media_type, response_body) = response_parts(response).await;
        assert_eq!(status, StatusCode::OK, "{accept}");
        // An optional charset parameter must not make the media-type check fail.
        assert_eq!(
            media_type
                .as_deref()
                .and_then(|value| value.split(';').next())
                .map(str::trim),
            Some(expected),
            "{accept}"
        );
        assert_eq!(
            response_body,
            json!({ "data": { "hello": "Hello, Sheri" } })
        );
    }
}

#[actix_web::test]
async fn unparseable_json_bodies_return_400() {
    let app = test::init_service(app()).await;
    // Truncated JSON, an empty body, and invalid UTF-8 outside and inside a string.
    for body in [&b"{"[..], b"", b"\xff", b"{\"query\":\"\xff\"}"] {
        let req = request("POST", Some("application/json"), None, body).to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, _) = response_parts(response).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    }
}

#[actix_web::test]
async fn invalid_request_fields_return_422() {
    let app = test::init_service(app()).await;
    for body in [
        json!({}),
        json!({ "query": 3 }),
        json!({ "query": "{ __typename }", "variables": [] }),
        json!({ "query": "{ __typename }", "operationName": 3 }),
    ] {
        let req = request("POST", Some("application/json"), None, body.to_string()).to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, _) = response_parts(response).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
}

#[actix_web::test]
async fn unsupported_request_media_type_returns_415() {
    let app = test::init_service(app()).await;
    let req = request(
        "POST",
        Some("text/plain"),
        None,
        json!({ "query": "{ __typename }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, _) = response_parts(response).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[actix_web::test]
async fn unacceptable_response_type_is_rejected_before_body_extraction() {
    let app = test::init_service(app()).await;
    let req = request("POST", Some("application/json"), None, "{")
        .insert_header((header::ACCEPT, "text/html"))
        .to_request();
    let response = test::call_service(&app, req).await;
    assert_eq!(response.status(), StatusCode::NOT_ACCEPTABLE);
    assert_eq!(response.headers().get(header::VARY).unwrap(), "Accept");
    assert!(response.headers().get(header::CONTENT_TYPE).is_none());
}

#[actix_web::test]
async fn json_configuration_preserves_body_limits_and_custom_errors() {
    let limited = test::init_service(app().app_data(web::JsonConfig::default().limit(8))).await;
    let req = request(
        "POST",
        Some("application/json"),
        None,
        json!({ "query": "{ __typename }" }).to_string(),
    )
    .to_request();
    let response = test::call_service(&limited, req).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let custom = test::init_service(
        app().app_data(
            web::JsonConfig::default()
                .error_handler(|_, _| actix_web::error::ErrorConflict("custom JSON error")),
        ),
    )
    .await;
    let req = request("POST", Some("application/json"), None, "{}").to_request();
    let response = test::call_service(&custom, req).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        test::read_body(response).await.as_ref(),
        b"custom JSON error"
    );
}

// Issue #30: expected HTTP contracts; implementations intentionally remain unchanged.

fn contract_state() -> web::Data<AppState> {
    contract_state_with(ExecutionOptions::default())
}

fn contract_state_with(options: ExecutionOptions) -> web::Data<AppState> {
    let mut state = app_state();
    state.options = options;
    state.schema = Schema::parse_and_validate(
        "type Query { hello(name: String!): String! nullableHello(name: String!): String }
         type Mutation { hello(name: String!): String! nullableHello(name: String!): String }
         type Subscription { hello(name: String!): String! }",
        "schema.graphql",
    )
    .unwrap();
    web::Data::new(state)
}

fn contract_app(
    state: web::Data<AppState>,
) -> App<
    impl ServiceFactory<
        ServiceRequest,
        Config = (),
        Response = ServiceResponse,
        Error = Error,
        InitError = (),
    >,
> {
    App::new().app_data(state).service(
        web::resource("/graphql")
            .route(web::get().to(graphql))
            .route(web::post().to(graphql)),
    )
}

#[actix_web::test]
async fn execution_status_and_body_follow_the_negotiated_json_contract() {
    use necrassrs_http::{GRAPHQL_JSON, JSON};

    let app = test::init_service(contract_app(contract_state())).await;
    let mut mismatches = Vec::new();
    for (accept, expected_media_type) in [
        (&[][..], JSON),
        (&[JSON][..], JSON),
        (&[GRAPHQL_JSON][..], GRAPHQL_JSON),
        (&["*/*"][..], GRAPHQL_JSON),
        (
            &["application/graphql-response+json; charset=utf-8"][..],
            GRAPHQL_JSON,
        ),
        (
            &["application/json;q=1, application/graphql-response+json;q=0.5"][..],
            JSON,
        ),
        (&["application/json;q=0.5", GRAPHQL_JSON][..], GRAPHQL_JSON),
        (&["application/graphql-response+json;q=0, */*"][..], JSON),
    ] {
        for operation in ["query", "mutation"] {
            for (selection, data, error_line, expected_status) in [
                (
                    "{ ok: hello(name: \"Sheri\") }",
                    json!({ "ok": "Hello, Sheri" }),
                    None,
                    200,
                ),
                (
                    "{ hello(name: \"Sheri\") @skip(if: true) }",
                    json!({}),
                    None,
                    200,
                ),
                (
                    "{\n  ok: hello(name: \"Sheri\")\n  failed: nullableHello(name: \"Unknown\")\n}",
                    json!({ "ok": "Hello, Sheri", "failed": null }),
                    Some(3),
                    294,
                ),
                (
                    "{\n  failed: hello(name: \"Unknown\")\n}",
                    Value::Null,
                    Some(2),
                    294,
                ),
            ] {
                let query = format!("{operation} {selection}");
                let payload = json!({ "query": query }).to_string();
                let mut request = test::TestRequest::post()
                    .uri("/graphql")
                    .insert_header((header::CONTENT_TYPE, JSON))
                    .set_payload(payload);
                for value in accept {
                    request = request.append_header((header::ACCEPT, *value));
                }
                let response = test::call_service(&app, request.to_request()).await;
                assert_eq!(response.headers().get(header::VARY).unwrap(), "Accept");
                let (status, media_type, body) = response_parts(response).await;
                assert_eq!(
                    media_type
                        .as_deref()
                        .unwrap()
                        .split(';')
                        .next()
                        .unwrap()
                        .trim(),
                    expected_media_type,
                    "Accept: {accept:?}, {query}"
                );
                let mut expected_body = json!({ "data": data });
                if let Some(line) = error_line {
                    expected_body["errors"] = json!([{
                        "message": "User \"Unknown\" was not found.",
                        "locations": [{ "line": line, "column": 11 }],
                        "path": ["failed"],
                        "extensions": { "code": "USER_NOT_FOUND" }
                    }]);
                }
                assert_eq!(body, expected_body, "Accept: {accept:?}, {query}");
                if status.as_u16() != expected_status {
                    mismatches.push(format!(
                        "Accept: {accept:?}, {query}: expected {expected_status}, got {status}"
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[actix_web::test]
async fn non_object_envelopes_are_rejected_before_dispatch() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for body in [
        json!(["{ hello(name: \"Sheri\") }", null, null]),
        json!("{ hello(name: \"Sheri\") }"),
        json!(3),
        json!(true),
        Value::Null,
    ] {
        let req = request("POST", Some("application/json"), None, body.to_string()).to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, _) = response_parts(response).await;
        assert_eq!(
            (status, state.dispatcher.calls.load(Ordering::SeqCst)),
            (StatusCode::UNPROCESSABLE_ENTITY, 0),
            "{body}"
        );
    }
}

#[actix_web::test]
async fn non_object_extensions_are_rejected_before_dispatch() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for extensions in [Value::Null, json!({}), json!({ "trace": true })] {
        let req = request(
            "POST",
            Some("application/json"),
            None,
            json!({
                "query": "{ hello(name: \"Sheri\") }",
                "variables": null,
                "operationName": null,
                "extensions": extensions,
                "unknown": true,
            })
            .to_string(),
        )
        .to_request();
        let (status, _, body) = response_parts(test::call_service(&app, req).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "data": { "hello": "Hello, Sheri" } }));
    }
    state.dispatcher.calls.store(0, Ordering::SeqCst);
    for extensions in [json!([]), json!(123), json!("invalid"), json!(true)] {
        let body =
            json!({ "query": "{ hello(name: \"Sheri\") }", "extensions": extensions }).to_string();
        let req = request_at("/graphql", "POST", Some("application/json"), None, body)
            .insert_header((header::ACCEPT, "application/json"))
            .to_request();
        let response = test::call_service(&app, req).await;
        let (status, _, _) = response_parts(response).await;
        assert_eq!(
            (status, state.dispatcher.calls.load(Ordering::SeqCst)),
            (StatusCode::UNPROCESSABLE_ENTITY, 0),
            "{extensions}"
        );
    }
}

#[actix_web::test]
async fn get_decodes_operation_variables_and_extensions() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let uri = "/graphql?query=query+First%7Bhello(name%3A%22Skip%22)%7D+query+Second(%24name%3AString!)%7Bhello(name%3A%24name)%7D&operationName=Second&variables=%7B%22name%22%3A%22Tachibana+Sheri%2B%22%7D&extensions=%7B%22trace%22%3Atrue%7D";
    let req = request_at(uri, "GET", None::<&str>, None, "")
        .insert_header((header::ACCEPT, "application/json"))
        .to_request();
    let response = test::call_service(&app, req).await;
    let (status, media_type, body) = response_parts(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        media_type.as_deref().unwrap().split(';').next(),
        Some("application/json")
    );
    assert_eq!(
        body,
        json!({ "data": { "hello": "Hello, Tachibana Sheri+" } })
    );
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 1);
}

#[actix_web::test]
async fn get_normalizes_empty_optional_parameters() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let uri =
        "/graphql?query=%7Bhello(name%3A%22Sheri%22)%7D&operationName=&variables=&extensions=";
    let req = request_at(uri, "GET", None::<&str>, None, "")
        .insert_header((header::ACCEPT, "application/json"))
        .to_request();
    let response = test::call_service(&app, req).await;
    let (status, _, body) = response_parts(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "data": { "hello": "Hello, Sheri" } }));
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 1);
}

#[actix_web::test]
async fn get_mutations_are_rejected_before_dispatch_even_with_a_json_body() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let uri = "/graphql?query=mutation+Update%7Bhello(name%3A%22Sheri%22)%7D&operationName=Update";
    // A JSON body must not bypass the safe-method restriction.
    let body =
        json!({ "query": "mutation Update { hello(name: \"Sheri\") }", "operationName": "Update" })
            .to_string();
    let req = request_at(uri, "GET", Some("application/json"), None, body)
        .insert_header((header::ACCEPT, "application/json"))
        .to_request();
    let response = test::call_service(&app, req).await;
    assert_eq!(
        (
            response.status(),
            state.dispatcher.calls.load(Ordering::SeqCst)
        ),
        (StatusCode::METHOD_NOT_ALLOWED, 0)
    );
    assert!(
        response
            .headers()
            .get(header::ALLOW)
            .unwrap()
            .to_str()
            .unwrap()
            .split(',')
            .any(|method| method.trim() == "POST")
    );
}

#[actix_web::test]
async fn request_errors_preserve_status_and_negotiated_json() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for (accept, expected_media_type) in [
        (
            "application/graphql-response+json",
            "application/graphql-response+json",
        ),
        ("application/json", "application/graphql-response+json"),
        // Section 5.1 treats a request that accepts only legacy JSON as accepting
        // GraphQL JSON, relabeling only 2xx responses, even after an explicit q=0.
        (
            "application/graphql-response+json;q=0, application/json",
            "application/graphql-response+json",
        ),
        (
            "application/json;q=1, application/graphql-response+json;q=0.1",
            "application/json",
        ),
    ] {
        for (query, expected_status) in [
            ("{", StatusCode::BAD_REQUEST),
            ("{ missing }", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let body = json!({ "query": query }).to_string();
            let req = request_at("/graphql", "POST", Some("application/json"), None, body)
                .insert_header((header::ACCEPT, accept))
                .to_request();
            let response = test::call_service(&app, req).await;
            let (status, media_type, body) = response_parts(response).await;
            assert_eq!(status, expected_status);
            assert_eq!(
                media_type.as_deref().unwrap().split(';').next(),
                Some(expected_media_type)
            );
            assert!(body.get("data").is_none());
            assert!(
                body["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty())
            );
            assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
        }
    }
}

#[actix_web::test]
async fn json_subscriptions_return_406_without_creating_a_source() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for accept in ["application/json", "application/graphql-response+json"] {
        let body = json!({ "query": "subscription { hello(name: \"Sheri\") }" }).to_string();
        let req = request_at("/graphql", "POST", Some("application/json"), None, body)
            .insert_header((header::ACCEPT, accept))
            .to_request();
        let response = test::call_service(&app, req).await;
        let (status, media_type, body) = response_parts(response).await;
        assert_eq!(
            (
                status,
                state.dispatcher.sources.load(Ordering::SeqCst),
                state.dispatcher.calls.load(Ordering::SeqCst)
            ),
            (StatusCode::NOT_ACCEPTABLE, 0, 0)
        );
        assert_eq!(
            media_type.as_deref().unwrap().split(';').next(),
            Some("application/graphql-response+json")
        );
        assert!(body.get("data").is_none());
        assert!(
            body["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
        );
    }
}

#[actix_web::test]
async fn unsupported_methods_preserve_405_regardless_of_accept() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let mut observed = Vec::new();
    for method in ["HEAD", "PUT", "DELETE", "OPTIONS"] {
        for accept in [
            "application/json",
            "text/html",
            "application/json;q=invalid",
        ] {
            let req = request(method, None, None, "")
                .insert_header((header::ACCEPT, accept))
                .to_request();
            let response = test::call_service(&app, req).await;
            observed.push((method, accept, response.status()));
        }
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
    assert_eq!(state.dispatcher.sources.load(Ordering::SeqCst), 0);
    assert!(
        observed
            .iter()
            .all(|(_, _, status)| *status == StatusCode::METHOD_NOT_ALLOWED),
        "Unsupported methods must retain 405: {observed:?}"
    );
}

#[actix_web::test]
async fn sse_only_get_mutations_are_not_acceptable() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let mut observed = Vec::new();
    for accept in [
        "application/json",
        "text/event-stream",
        "text/event-stream, application/json;q=0",
    ] {
        let req = request_at(
            "/graphql?query=mutation%7Bhello(name%3A%22Sheri%22)%7D",
            "GET",
            None,
            None,
            "",
        )
        .insert_header((header::ACCEPT, accept))
        .to_request();
        let response = test::call_service(&app, req).await;
        let status = response.status();
        let allows_post = response
            .headers()
            .get(header::ALLOW)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(',').any(|method| method.trim() == "POST"));
        let body = test::read_body(response).await;
        observed.push((status, allows_post, body.is_empty()));
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
    assert_eq!(state.dispatcher.sources.load(Ordering::SeqCst), 0);
    // Media type negotiation precedes the mutation check, as in graphql-http; a
    // client that accepts JSON receives the 405 request error body.
    assert_eq!(
        observed,
        vec![
            (StatusCode::METHOD_NOT_ALLOWED, true, false),
            (StatusCode::NOT_ACCEPTABLE, false, true),
            (StatusCode::NOT_ACCEPTABLE, false, true),
        ]
    );
}

/// Builds a GET target that carries `query` as its only parameter.
fn get_target(query: &str) -> String {
    let mut target = String::from("/graphql?query=");
    for byte in query.bytes() {
        if byte.is_ascii_alphanumeric() {
            target.push(char::from(byte));
        } else {
            target.push_str(&format!("%{byte:02X}"));
        }
    }
    target
}

/// Sends `query` over GET and returns the status, whether `Allow` lists POST, and the body.
async fn get_query(state: web::Data<AppState>, query: &str) -> (StatusCode, bool, Value) {
    let app = test::init_service(contract_app(state)).await;
    let req = test::TestRequest::get()
        .uri(&get_target(query))
        .insert_header((header::ACCEPT, "application/json"))
        .to_request();
    let response = test::call_service(&app, req).await;
    let allows_post = response
        .headers()
        .get(header::ALLOW)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|method| method.trim() == "POST"));
    let (status, _, body) = response_parts(response).await;
    (status, allows_post, body)
}

#[actix_web::test]
async fn get_mutations_receive_405_with_a_request_error_after_validation() {
    let state = contract_state();
    for query in [
        "mutation { hello(name: \"Sheri\") }",
        // The mutation is rejected before its variables are coerced.
        "mutation($name: String!) { hello(name: $name) }",
    ] {
        let (status, allows_post, body) = get_query(state.clone(), query).await;
        assert_eq!(
            (status, allows_post),
            (StatusCode::METHOD_NOT_ALLOWED, true),
            "{query}"
        );
        assert!(body.get("data").is_none(), "{query}: {body}");
        assert!(
            body["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty()),
            "{query}: {body}"
        );
    }
    // Syntax and validation errors keep their own statuses.
    for (query, expected) in [
        ("mutation {", StatusCode::BAD_REQUEST),
        ("mutation { missing }", StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let (status, allows_post, body) = get_query(state.clone(), query).await;
        assert_eq!((status, allows_post), (expected, false), "{query}");
        assert!(body.get("data").is_none(), "{query}: {body}");
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}

#[actix_web::test]
async fn get_mutations_over_the_configured_token_limit_are_syntax_errors() {
    let state = contract_state_with(ExecutionOptions {
        token_limit: 4,
        ..ExecutionOptions::default()
    });

    let (status, allows_post, body) =
        get_query(state.clone(), "mutation { hello(name: \"Sheri\") }").await;

    assert_eq!((status, allows_post), (StatusCode::BAD_REQUEST, false));
    assert!(body.get("data").is_none(), "{body}");
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}

#[actix_web::test]
async fn sse_only_valid_requests_are_rejected_before_dispatch_on_json_routes() {
    let cases = [
        ("GET", "/graphql?query=%7Bhello(name%3A%22Sheri%22)%7D", ""),
        ("POST", "/graphql", "{ hello(name: \"Sheri\") }"),
        ("POST", "/graphql", "mutation { hello(name: \"Sheri\") }"),
    ];
    let mut observed = Vec::new();
    for (method, uri, query) in cases {
        let state = contract_state();
        let app = test::init_service(contract_app(state.clone())).await;
        let body = if method == "GET" {
            String::new()
        } else {
            json!({ "query": query }).to_string()
        };
        let req = request_at(uri, method, Some("application/json"), None, body)
            .insert_header((header::ACCEPT, "text/event-stream"))
            .to_request();
        let response = test::call_service(&app, req).await;
        let status = response.status();
        let body = test::read_body(response).await;
        observed.push((
            status,
            state.dispatcher.calls.load(Ordering::SeqCst),
            state.dispatcher.sources.load(Ordering::SeqCst),
            body.is_empty(),
        ));
    }
    assert_eq!(
        observed,
        vec![(StatusCode::NOT_ACCEPTABLE, 0, 0, true); cases.len()],
        "GET query, POST query, and POST mutation must fail before execution"
    );
}

#[actix_web::test]
async fn sse_only_transport_failures_preserve_status_with_an_empty_body() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    for (content_type, body, expected_status) in [
        ("application/json", "{", StatusCode::BAD_REQUEST),
        ("application/json", "{}", StatusCode::UNPROCESSABLE_ENTITY),
        ("text/plain", "{}", StatusCode::UNSUPPORTED_MEDIA_TYPE),
    ] {
        let req = request_at("/graphql", "POST", Some(content_type), None, body)
            .insert_header((header::ACCEPT, "text/event-stream"))
            .to_request();
        let response = test::call_service(&app, req).await;
        assert_eq!(response.status(), expected_status, "{content_type} {body}");
        assert!(test::read_body(response).await.is_empty());
        assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
        assert_eq!(state.dispatcher.sources.load(Ordering::SeqCst), 0);
    }
}

/// Returns the status, headers, and raw body of a response.
async fn raw_parts<B: MessageBody>(
    response: ServiceResponse<B>,
) -> (StatusCode, HeaderMap, web::Bytes) {
    let (status, headers) = (response.status(), response.headers().clone());
    (status, headers, test::read_body(response).await)
}

/// Builds a GET or POST request for `query` with the given `Accept` value.
fn query_request(method: &str, accept: &str, query: &str) -> test::TestRequest {
    if method == "GET" {
        test::TestRequest::get().uri(&get_target(query))
    } else {
        request(
            "POST",
            Some("application/json"),
            None,
            json!({ "query": query }).to_string(),
        )
    }
    .insert_header((header::ACCEPT, accept))
}

fn content_type(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str().unwrap().split(';').next().unwrap().trim())
}

#[actix_web::test]
async fn get_without_query_or_with_non_object_parameters_returns_422_before_dispatch() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let target = get_target("{ hello(name: \"Sheri\") }");
    let accepted = format!("{target}&variables=%7B%7D&extensions=%7B%22trace%22%3Atrue%7D");
    let (status, _, body) =
        raw_parts(test::call_service(&app, query_request_at(&accepted).to_request()).await).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    state.dispatcher.calls.store(0, Ordering::SeqCst);

    let mut cases = vec![
        ("/graphql".to_owned(), "missing field `query`"),
        (
            "/graphql?operationName=A&variables=%7B%7D".to_owned(),
            "missing field `query`",
        ),
    ];
    for parameter in ["variables", "extensions"] {
        for (value, diagnostic) in [
            ("%5B%5D", "invalid type: sequence, expected a map"),
            ("3", "invalid type: integer `3`, expected a map"),
            ("%22x%22", "invalid type: string \"x\", expected a map"),
            ("true", "invalid type: boolean `true`, expected a map"),
            ("%7B", "EOF while parsing an object"),
        ] {
            cases.push((format!("{target}&{parameter}={value}"), diagnostic));
        }
    }
    for (target, diagnostic) in cases {
        let (status, headers, body) =
            raw_parts(test::call_service(&app, query_request_at(&target).to_request()).await).await;
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert_eq!(
            (status, content_type(&headers)),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("text/plain")),
            "{target}"
        );
        assert!(body.contains(diagnostic), "{target}: {body}");
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}

fn query_request_at(target: &str) -> test::TestRequest {
    test::TestRequest::get()
        .uri(target)
        .insert_header((header::ACCEPT, "application/json"))
}

#[actix_web::test]
async fn post_accepts_a_utf8_charset_and_decodes_non_ascii_text() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let payload = json!({
        "query": "query($name: String!) { a: hello(name: $name) b: hello(name: \"Ünïcödé 名探偵 🔍\") }",
        "variables": { "name": "立花シェリー" },
    })
    .to_string();
    assert!(!payload.is_ascii());
    for content_type in [
        "application/json",
        "application/json; charset=utf-8",
        "application/json;charset=UTF-8",
    ] {
        let req = request("POST", Some(content_type), None, payload.clone()).to_request();
        let (status, _, body) = response_parts(test::call_service(&app, req).await).await;
        assert_eq!(status, StatusCode::OK, "{content_type}");
        assert_eq!(
            body,
            json!({ "data": { "a": "Hello, 立花シェリー", "b": "Hello, Ünïcödé 名探偵 🔍" } }),
            "{content_type}"
        );
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 6);
}

#[actix_web::test]
async fn accept_media_types_and_parameter_names_match_case_insensitively() {
    use necrassrs_http::{GRAPHQL_JSON, JSON};

    // The lowercase forms are covered by negotiates_graphql_response_media_type.
    let app = test::init_service(contract_app(contract_state())).await;
    for (accept, expected) in [
        ("APPLICATION/GRAPHQL-RESPONSE+JSON", GRAPHQL_JSON),
        ("Application/Json", JSON),
        (
            "application/graphql-response+json;Q=0.5, application/json;Q=1",
            JSON,
        ),
        (
            "Application/GraphQL-Response+JSON;Q=0, APPLICATION/JSON",
            JSON,
        ),
        ("application/json;CHARSET=UTF-8", JSON),
    ] {
        let request = query_request("POST", accept, "{ hello(name: \"Sheri\") }");
        let (status, headers, body) =
            raw_parts(test::call_service(&app, request.to_request()).await).await;
        assert_eq!(
            (status, content_type(&headers)),
            (StatusCode::OK, Some(expected)),
            "{accept}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({ "data": { "hello": "Hello, Sheri" } })
        );
    }
}

#[actix_web::test]
async fn malformed_accept_headers_return_406_before_dispatch() {
    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let query = "{ hello(name: \"Sheri\") }";
    for method in ["GET", "POST"] {
        let (status, _, _) = raw_parts(
            test::call_service(
                &app,
                query_request(method, "application/json;q=0.5", query).to_request(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{method}");
    }
    state.dispatcher.calls.store(0, Ordering::SeqCst);
    for method in ["GET", "POST"] {
        for accept in [
            "application/json;q=0.5;q=1",
            "application/json;q=1;q=1",
            "application/json, text/html;q=0;q=0",
            "application/json;q=2",
            "application/json;q=high",
            "application/",
        ] {
            let (status, headers, body) = raw_parts(
                test::call_service(&app, query_request(method, accept, query).to_request()).await,
            )
            .await;
            assert_eq!(
                (status, content_type(&headers), body.as_ref()),
                (StatusCode::NOT_ACCEPTABLE, None, &b""[..]),
                "{method} {accept}"
            );
            assert_eq!(headers.get(header::VARY).unwrap(), "Accept");
        }
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}

#[actix_web::test]
async fn extraction_errors_do_not_use_the_graphql_response_media_type() {
    use necrassrs_http::GRAPHQL_JSON;

    let state = contract_state();
    let app = test::init_service(contract_app(state.clone())).await;
    let valid = json!({ "query": "{ hello(name: \"Sheri\") }" }).to_string();
    let oversized = vec![b' '; 2 * 1024 * 1024 + 1];
    let variables = format!("{}&variables=%5B%5D", get_target("{ __typename }"));
    for accept in [
        GRAPHQL_JSON,
        "application/json",
        "application/graphql-response+json;q=0, application/json",
    ] {
        for (method, target, request_type, body, expected) in [
            (
                "POST",
                "/graphql",
                Some("application/json"),
                b"{".to_vec(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "POST",
                "/graphql",
                Some("text/plain"),
                valid.clone().into_bytes(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            // The Axum adapter's unit tests cover a missing Content-Type at the extractor.
            (
                "POST",
                "/graphql",
                None,
                valid.clone().into_bytes(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (
                "POST",
                "/graphql",
                Some("application/json"),
                oversized.clone(),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                "POST",
                "/graphql",
                Some("application/json"),
                b"{}".to_vec(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "GET",
                "/graphql",
                None,
                Vec::new(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "GET",
                variables.as_str(),
                None,
                Vec::new(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let request = request_at(target, method, request_type, None, body)
                .insert_header((header::ACCEPT, accept));
            let (status, headers, _) =
                raw_parts(test::call_service(&app, request.to_request()).await).await;
            assert_eq!(
                status, expected,
                "{accept}: {method} {target} {request_type:?}"
            );
            assert_ne!(
                content_type(&headers),
                Some(GRAPHQL_JSON),
                "{accept}: {method} {target} {request_type:?}"
            );
        }
    }
    assert_eq!(state.dispatcher.calls.load(Ordering::SeqCst), 0);
}
