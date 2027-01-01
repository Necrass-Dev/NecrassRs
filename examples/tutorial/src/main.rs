use std::sync::{Arc, Mutex, MutexGuard};

use axum::{Router, extract::State, routing::get};
use necrassrs::{Schema, Valid};
use necrassrs_axum::{GraphQLRequest, GraphQLResponse, graphiql_html, negotiate_response};

mod generated;
mod options;
mod resolvers;

use resolvers::Board;

pub struct Context {
    pub board: Arc<Mutex<Board>>,
}

impl Context {
    pub fn lock_board(&self) -> Result<MutexGuard<'_, Board>, necrassrs::ResolverError> {
        self.board
            .lock()
            .map_err(|_| necrassrs::ResolverError::new("Board is unavailable"))
    }
}

struct AppState {
    schema: Valid<Schema>,
    dispatcher: generated::dispatch::SchemaDispatcher<resolvers::Query, resolvers::Mutation>,
    execution_options: necrassrs::ExecutionOptions,
    board: Arc<Mutex<Board>>,
}

async fn graphql(
    State(state): State<Arc<AppState>>,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    let context = Context {
        board: Arc::clone(&state.board),
    };
    GraphQLResponse(
        necrassrs::execute_with_options(
            &state.schema,
            &request,
            &state.dispatcher,
            &context,
            state.execution_options,
        )
        .await,
    )
}

fn app() -> Router {
    let schema = Schema::parse_and_validate(generated::SDL, "embedded.graphql").unwrap();
    let state = Arc::new(AppState {
        schema,
        dispatcher: generated::dispatch::SchemaDispatcher::new(
            resolvers::Query,
            resolvers::Mutation,
        ),
        execution_options: options::execution_options(),
        board: Arc::new(Mutex::new(Board::seeded())),
    });
    Router::new()
        .route(
            "/graphql",
            get(graphql)
                .post(graphql)
                .route_layer(axum::middleware::from_fn(negotiate_response)),
        )
        .route("/graphiql", get(|| async { graphiql_html("/graphql") }))
        .with_state(state)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, app()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn execute(app: &Router, document: &str) -> (StatusCode, Value) {
        let response = app
            .clone()
            .oneshot(
                Request::post("/graphql")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "query": document }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn seeded_tasks_resolve_stored_fields_and_assignees() {
        let (status, response) = execute(
            &app(),
            r#"{
                tasks { id title status assignee { id name } }
                task(id: "2") { title }
                missing: task(id: "404") { title }
            }"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response,
            json!({
                "data": {
                    "tasks": [
                        {
                            "id": "1",
                            "title": "Write the schema",
                            "status": "DONE",
                            "assignee": { "id": "alice", "name": "Alice" }
                        },
                        {
                            "id": "2",
                            "title": "Implement the resolvers",
                            "status": "OPEN",
                            "assignee": null
                        }
                    ],
                    "task": { "title": "Implement the resolvers" },
                    "missing": null
                }
            })
        );
    }

    #[tokio::test]
    async fn mutations_run_in_order_and_persist_across_requests() {
        let app = app();
        let (status, response) = execute(
            &app,
            r#"mutation {
                createTask(title: "Ship it", assigneeId: "bob") {
                    id status assignee { name }
                }
                completeTask(id: "3") { id status }
            }"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response,
            json!({
                "data": {
                    "createTask": { "id": "3", "status": "OPEN", "assignee": { "name": "Bob" } },
                    "completeTask": { "id": "3", "status": "DONE" }
                }
            })
        );

        let (status, response) = execute(
            &app,
            r#"mutation {
                omitted: createTask(title: "No assignee") { id assignee { id } }
                explicit: createTask(title: "Null assignee", assigneeId: null) { id assignee { id } }
            }"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response,
            json!({
                "data": {
                    "omitted": { "id": "4", "assignee": null },
                    "explicit": { "id": "5", "assignee": null }
                }
            })
        );

        let (status, response) = execute(
            &app,
            r#"{ task(id: "3") { title status assignee { id } } tasks { id } }"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response,
            json!({
                "data": {
                    "task": { "title": "Ship it", "status": "DONE", "assignee": { "id": "bob" } },
                    "tasks": [{ "id": "1" }, { "id": "2" }, { "id": "3" }, { "id": "4" }, { "id": "5" }]
                }
            })
        );
    }

    #[tokio::test]
    async fn resolver_errors_are_reported_without_changing_the_board() {
        let app = app();
        for (document, field, message) in [
            (
                r#"mutation { completeTask(id: "404") { id } }"#,
                "completeTask",
                "Task not found",
            ),
            (
                r#"mutation { createTask(title: "  ") { id } }"#,
                "createTask",
                "Task title cannot be empty",
            ),
            (
                r#"mutation { createTask(title: "Ship it", assigneeId: "mallory") { id } }"#,
                "createTask",
                "Unknown member",
            ),
        ] {
            let (status, response) = execute(&app, document).await;
            assert_eq!(status.as_u16(), 294);
            assert_eq!(
                response,
                json!({
                    "errors": [{
                        "message": message,
                        "locations": [{ "line": 1, "column": 12 }],
                        "path": [field]
                    }],
                    "data": null
                })
            );
        }

        let (status, response) = execute(&app, "{ tasks { id } }").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            response,
            json!({ "data": { "tasks": [{ "id": "1" }, { "id": "2" }] } })
        );
    }

    #[tokio::test]
    async fn graphiql_page_uses_a_separate_ui_route() {
        let response = app()
            .oneshot(Request::get("/graphiql").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        let html = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let html = std::str::from_utf8(&html).unwrap();
        assert!(html.contains("data-endpoint=\"/graphql\""));
    }

    #[tokio::test]
    async fn graphql_get_returns_query_data_instead_of_graphiql() {
        let response = app()
            .oneshot(
                Request::get("/graphql?query=%7B__typename%7D")
                    .header(header::ACCEPT, "application/graphql-response+json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .split(';')
                .next(),
            Some("application/graphql-response+json"),
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "data": { "__typename": "Query" } }));
    }

    async fn run_in_process(
        request: &necrassrs::Request,
        context: &Context,
    ) -> necrassrs::Response {
        let schema = Schema::parse_and_validate(generated::SDL, "embedded.graphql").unwrap();
        let dispatcher =
            generated::dispatch::SchemaDispatcher::new(resolvers::Query, resolvers::Mutation);
        necrassrs::execute_with_options(
            &schema,
            request,
            &dispatcher,
            context,
            options::execution_options(),
        )
        .await
    }

    #[tokio::test]
    async fn in_process_query_with_variables_resolves_without_http() {
        let context = Context {
            board: Arc::new(Mutex::new(Board::seeded())),
        };
        let mut variables = necrassrs::JsonMap::new();
        variables.insert("id", "2".into());
        let request =
            necrassrs::Request::new("query GetTask($id: ID!) { task(id: $id) { title } }")
                .with_operation_name("GetTask")
                .with_variables(variables);

        let response = run_in_process(&request, &context).await;
        assert!(!response.has_errors(), "unexpected errors: {response:?}");
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            json!({ "data": { "task": { "title": "Implement the resolvers" } } }),
        );
    }

    #[tokio::test]
    async fn in_process_errors_classify_request_and_execution_failures() {
        let context = Context {
            board: Arc::new(Mutex::new(Board::seeded())),
        };

        let invalid = run_in_process(&necrassrs::Request::new("{ unknownField }"), &context).await;
        assert!(
            invalid.is_request_error(),
            "expected request error: {invalid:?}"
        );
        assert!(invalid.has_errors());
        assert_eq!(invalid.errors().len(), 1);
        assert!(invalid.errors()[0].message.contains("unknownField"));

        let failed = run_in_process(
            &necrassrs::Request::new(r#"mutation { completeTask(id: "404") { id } }"#),
            &context,
        )
        .await;
        assert!(
            failed.is_execution_error(),
            "expected execution error: {failed:?}"
        );
        assert!(failed.has_errors());
        assert_eq!(failed.errors().len(), 1);
        assert_eq!(failed.errors()[0].message, "Task not found");
        assert_eq!(serde_json::to_value(&failed).unwrap()["data"], Value::Null);
    }
}
