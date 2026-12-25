//! Integration tests for the batch-loading guide pattern using the
//! `dataloader` crate stored in a per-request Context.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dataloader::{BatchFn, cached::Loader};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, Request, ResolvedObject, ResolvedValue, ResolverError,
    Schema, execute,
};
use serde_json::{Value, json};

const SDL: &str = r#"
type Query {
  posts: [Post!]!
}

type Post {
  id: ID!
  title: String!
  author: User
}

type User {
  id: ID!
  name: String!
}
"#;

#[derive(Clone)]
struct UserRow {
    id: String,
    name: String,
}

#[derive(Default)]
struct UserStore {
    rows: Mutex<HashMap<String, UserRow>>,
    batch_calls: AtomicUsize,
    recorded_batches: Mutex<Vec<Vec<String>>>,
}

impl UserStore {
    fn with_users(users: &[(&str, &str)]) -> Arc<Self> {
        let rows = users
            .iter()
            .map(|(id, name)| {
                (
                    (*id).to_owned(),
                    UserRow {
                        id: (*id).to_owned(),
                        name: (*name).to_owned(),
                    },
                )
            })
            .collect();
        Arc::new(Self {
            rows: Mutex::new(rows),
            batch_calls: AtomicUsize::new(0),
            recorded_batches: Mutex::new(Vec::new()),
        })
    }

    fn set_name(&self, id: &str, name: &str) {
        if let Some(row) = self.rows.lock().unwrap().get_mut(id) {
            row.name = name.to_owned();
        }
    }

    fn find_by_ids(&self, keys: &[String]) -> HashMap<String, UserRow> {
        self.batch_calls.fetch_add(1, Ordering::SeqCst);
        let mut sorted_keys = keys.to_vec();
        sorted_keys.sort();
        self.recorded_batches.lock().unwrap().push(sorted_keys);

        let rows = self.rows.lock().unwrap();
        keys.iter()
            .filter_map(|key| rows.get(key).cloned().map(|row| (key.clone(), row)))
            .collect()
    }

    fn batch_calls(&self) -> usize {
        self.batch_calls.load(Ordering::SeqCst)
    }

    fn recorded_batches(&self) -> Vec<Vec<String>> {
        self.recorded_batches.lock().unwrap().clone()
    }
}

struct UserBatcher {
    store: Arc<UserStore>,
}

impl BatchFn<String, Result<UserRow, String>> for UserBatcher {
    async fn load(&mut self, keys: &[String]) -> HashMap<String, Result<UserRow, String>> {
        self.store
            .find_by_ids(keys)
            .into_iter()
            .map(|(id, row)| (id, Ok(row)))
            .collect()
    }
}

struct Loaders {
    users: Loader<String, Result<UserRow, String>, UserBatcher>,
}

struct Context {
    posts: Vec<PostRow>,
    loaders: Loaders,
}

#[derive(Clone)]
struct PostRow {
    id: String,
    title: String,
    author_id: String,
}

impl Context {
    fn new(posts: Vec<PostRow>, store: Arc<UserStore>) -> Self {
        let users = Loader::new(UserBatcher { store });
        Self {
            posts,
            loaders: Loaders { users },
        }
    }
}

struct RootDispatcher;

struct Post {
    id: String,
    title: String,
    author_id: String,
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
        _args: &'a JsonMap,
    ) -> Result<ResolvedValue<Context>, ResolverError> {
        match (coordinate.parent_type, coordinate.field) {
            ("Query", "posts") => Ok(ResolvedValue::List(
                context
                    .posts
                    .iter()
                    .cloned()
                    .map(|row| {
                        ResolvedValue::Object(Box::new(Post {
                            id: row.id,
                            title: row.title,
                            author_id: row.author_id,
                        }))
                    })
                    .collect(),
            )),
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
                "title" => Ok(ResolvedValue::Json(self.title.clone().into())),
                "author" => {
                    let loaded = context
                        .loaders
                        .users
                        .try_load(self.author_id.clone())
                        .await
                        .map_err(|_| ResolverError::new("author not found"))?
                        .map_err(ResolverError::new)?;
                    Ok(ResolvedValue::Object(Box::new(User {
                        id: loaded.id,
                        name: loaded.name,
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

async fn execute_with(posts: Vec<PostRow>, store: Arc<UserStore>, document: &str) -> Value {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let request = Request::new(document);
    let context = Context::new(posts, store);
    let response = assert_send(execute(&schema, &request, &RootDispatcher, &context)).await;
    serde_json::to_value(&response).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn dataloader_batches_and_deduplicates_list_authors_into_one_call() {
    let store = UserStore::with_users(&[("u1", "Ada"), ("u2", "Grace")]);
    let posts = vec![
        PostRow {
            id: "p1".to_owned(),
            title: "First".to_owned(),
            author_id: "u1".to_owned(),
        },
        PostRow {
            id: "p2".to_owned(),
            title: "Second".to_owned(),
            author_id: "u2".to_owned(),
        },
        PostRow {
            id: "p3".to_owned(),
            title: "Third".to_owned(),
            author_id: "u1".to_owned(),
        },
    ];

    let body = execute_with(
        posts,
        Arc::clone(&store),
        "{ posts { id title author { id name } } }",
    )
    .await;

    assert_eq!(
        body,
        json!({
            "data": {
                "posts": [
                    { "id": "p1", "title": "First", "author": { "id": "u1", "name": "Ada" } },
                    { "id": "p2", "title": "Second", "author": { "id": "u2", "name": "Grace" } },
                    { "id": "p3", "title": "Third", "author": { "id": "u1", "name": "Ada" } }
                ]
            }
        })
    );
    assert_eq!(store.batch_calls(), 1);
    assert_eq!(store.recorded_batches(), vec![vec!["u1", "u2"]]);
}

#[tokio::test(flavor = "current_thread")]
async fn per_request_context_does_not_share_loader_cache_across_requests() {
    let store = UserStore::with_users(&[("u1", "Ada")]);
    let posts = vec![PostRow {
        id: "p1".to_owned(),
        title: "First".to_owned(),
        author_id: "u1".to_owned(),
    }];

    let first = execute_with(
        posts.clone(),
        Arc::clone(&store),
        "{ posts { author { name } } }",
    )
    .await;
    store.set_name("u1", "Ada Lovelace");
    let second = execute_with(posts, Arc::clone(&store), "{ posts { author { name } } }").await;

    assert_eq!(first["data"]["posts"][0]["author"]["name"], "Ada");
    assert_eq!(second["data"]["posts"][0]["author"]["name"], "Ada Lovelace");
    assert_eq!(store.batch_calls(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn missing_key_in_batch_produces_field_error_without_panicking() {
    let store = UserStore::with_users(&[("u1", "Ada")]);
    let posts = vec![
        PostRow {
            id: "p1".to_owned(),
            title: "Found".to_owned(),
            author_id: "u1".to_owned(),
        },
        PostRow {
            id: "p2".to_owned(),
            title: "Missing".to_owned(),
            author_id: "u999".to_owned(),
        },
    ];

    let body = execute_with(
        posts,
        Arc::clone(&store),
        "{ posts { id author { name } } }",
    )
    .await;

    assert_eq!(
        body["data"],
        json!({
            "posts": [
                { "id": "p1", "author": { "name": "Ada" } },
                { "id": "p2", "author": null }
            ]
        })
    );
    assert_eq!(body["errors"][0]["message"], "author not found");
    assert_eq!(body["errors"][0]["path"], json!(["posts", 1, "author"]));
    assert_eq!(store.batch_calls(), 1);
}
