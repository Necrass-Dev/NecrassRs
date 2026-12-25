//! Deterministic regression tests for the execution model's batching guarantee
//! and its documented limits, using a minimal yield-based loader with no
//! external dataloader dependency.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedObject, ResolvedValue,
    ResolverError, Schema, execute,
};
use serde_json::{Value, json};

const SDL: &str = r#"
type Query {
  posts(count: Int!): [Post!]!
  staggeredPosts: [Post!]!
  user(id: ID!): User!
}

type Mutation {
  touch(id: ID!): String!
}

type Post {
  id: ID!
  author: User!
}

type User {
  id: ID!
  name: String!
}
"#;

#[derive(Default)]
struct YieldBatchLoader {
    pending: Mutex<Vec<String>>,
    batches: Mutex<Vec<Vec<String>>>,
}

impl YieldBatchLoader {
    async fn load(&self, key: String) -> String {
        self.pending.lock().unwrap().push(key.clone());

        // Yield once so sibling fields and list items polled in the same round
        // can enqueue their keys before the batch is flushed.
        tokio::task::yield_now().await;

        let batch = std::mem::take(&mut *self.pending.lock().unwrap());
        if !batch.is_empty() {
            self.batches.lock().unwrap().push(batch);
        }

        format!("User {key}")
    }

    fn batches(&self) -> Vec<Vec<String>> {
        self.batches.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct Context {
    users: YieldBatchLoader,
}

struct RootDispatcher;

struct Post {
    id: String,
    author_id: String,
    delay_yields: usize,
}

struct User {
    id: String,
    name: String,
}

fn assert_send<F: Future + Send>(future: F) -> F {
    future
}

impl Dispatcher<Context> for RootDispatcher {
    async fn resolve<'a>(
        &'a self,
        context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        args: &'a JsonMap,
    ) -> Result<ResolvedValue<Context>, ResolverError> {
        match (coordinate.parent_type, coordinate.field) {
            ("Query", "posts") => {
                let count = args.get("count").and_then(JsonValue::as_i64).unwrap_or(0) as usize;
                let items = (0..count)
                    .map(|index| {
                        ResolvedValue::Object(Box::new(Post {
                            id: format!("p{index}"),
                            author_id: format!("u{index}"),
                            delay_yields: 0,
                        }))
                    })
                    .collect();
                Ok(ResolvedValue::List(items))
            }
            ("Query", "staggeredPosts") => {
                let items = vec![
                    ResolvedValue::Object(Box::new(Post {
                        id: "p0".to_owned(),
                        author_id: "u0".to_owned(),
                        delay_yields: 0,
                    })),
                    ResolvedValue::Object(Box::new(Post {
                        id: "p1".to_owned(),
                        author_id: "u1".to_owned(),
                        delay_yields: 2,
                    })),
                ];
                Ok(ResolvedValue::List(items))
            }
            ("Query", "user") => {
                let id = args
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .to_owned();
                let name = context.users.load(id.clone()).await;
                Ok(ResolvedValue::Object(Box::new(User { id, name })))
            }
            ("Mutation", "touch") => {
                let id = args
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .to_owned();
                let name = context.users.load(id).await;
                Ok(ResolvedValue::Json(name.into()))
            }
            _ => Err(ResolverError::new("unexpected root field")),
        }
    }
}

impl ResolvedObject<Context> for Post {
    fn type_name(&self) -> &'static str {
        "Post"
    }

    fn resolve<'a>(
        &'a self,
        context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _args: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "id" => Ok(ResolvedValue::Json(self.id.clone().into())),
                "author" => {
                    for _ in 0..self.delay_yields {
                        tokio::task::yield_now().await;
                    }
                    let name = context.users.load(self.author_id.clone()).await;
                    Ok(ResolvedValue::Object(Box::new(User {
                        id: self.author_id.clone(),
                        name,
                    })))
                }
                _ => Err(ResolverError::new("unexpected Post field")),
            }
        })
    }
}

impl ResolvedObject<Context> for User {
    fn type_name(&self) -> &'static str {
        "User"
    }

    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _args: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "id" => Ok(ResolvedValue::Json(self.id.clone().into())),
                "name" => Ok(ResolvedValue::Json(self.name.clone().into())),
                _ => Err(ResolverError::new("unexpected User field")),
            }
        })
    }
}

async fn run(document: &str) -> (Value, Vec<Vec<String>>) {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let request = Request::new(document);
    let context = Context::default();
    let response = assert_send(execute(&schema, &request, &RootDispatcher, &context)).await;
    let body = serde_json::to_value(&response).unwrap();
    (body, context.users.batches())
}

#[tokio::test(flavor = "current_thread")]
async fn list_items_batch_into_a_single_call() {
    let (body, batches) = run("{ posts(count: 5) { id author { name } } }").await;

    assert_eq!(
        body,
        json!({
            "data": {
                "posts": [
                    { "id": "p0", "author": { "name": "User u0" } },
                    { "id": "p1", "author": { "name": "User u1" } },
                    { "id": "p2", "author": { "name": "User u2" } },
                    { "id": "p3", "author": { "name": "User u3" } },
                    { "id": "p4", "author": { "name": "User u4" } }
                ]
            }
        })
    );
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0], vec!["u0", "u1", "u2", "u3", "u4"]);
}

#[tokio::test(flavor = "current_thread")]
async fn sibling_aliased_fields_batch_into_a_single_call() {
    let (body, batches) =
        run("{ a: user(id: \"u1\") { name } b: user(id: \"u2\") { name } c: user(id: \"u3\") { name } }")
            .await;

    assert_eq!(
        body,
        json!({
            "data": {
                "a": { "name": "User u1" },
                "b": { "name": "User u2" },
                "c": { "name": "User u3" }
            }
        })
    );
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0], vec!["u1", "u2", "u3"]);
}

#[tokio::test(flavor = "current_thread")]
async fn staggered_parents_split_into_separate_batches() {
    let (body, batches) = run("{ staggeredPosts { id author { name } } }").await;

    assert_eq!(
        body,
        json!({
            "data": {
                "staggeredPosts": [
                    { "id": "p0", "author": { "name": "User u0" } },
                    { "id": "p1", "author": { "name": "User u1" } }
                ]
            }
        })
    );
    assert_eq!(batches, vec![vec!["u0"], vec!["u1"]]);
}

#[tokio::test(flavor = "current_thread")]
async fn top_level_mutation_fields_do_not_batch_across_each_other() {
    let (body, batches) =
        run("mutation { first: touch(id: \"m1\") second: touch(id: \"m2\") }").await;

    assert_eq!(
        body,
        json!({
            "data": {
                "first": "User m1",
                "second": "User m2"
            }
        })
    );
    assert_eq!(batches, vec![vec!["m1"], vec!["m2"]]);
}
