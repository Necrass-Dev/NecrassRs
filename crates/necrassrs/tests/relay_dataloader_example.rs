use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dataloader::{BatchFn, cached::Loader};
use necrassrs::relay::{
    Connection, Cursor, Direction, Edge, GlobalId, PageInfo, PaginationArgs, RelayError,
};
use necrassrs::{
    Dispatcher, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedObject, ResolvedValue,
    ResolverError, Schema, execute,
};

const SDL: &str = r#"
interface Node {
  id: ID!
}

type PageInfo {
  hasPreviousPage: Boolean!
  hasNextPage: Boolean!
  startCursor: String
  endCursor: String
}

type Post implements Node {
  id: ID!
  title: String!
}

type PostEdge {
  cursor: String!
  node: Post!
}

type PostConnection {
  edges: [PostEdge!]!
  pageInfo: PageInfo!
}

type User implements Node {
  id: ID!
  name: String!
  posts(first: Int, after: String, last: Int, before: String): PostConnection!
}

type UserEdge {
  cursor: String!
  node: User!
}

type UserConnection {
  edges: [UserEdge!]!
  pageInfo: PageInfo!
}

type Query {
  users(first: Int, after: String, last: Int, before: String): UserConnection!
  node(id: ID!): Node
  nodes(ids: [ID!]!): [Node]!
}
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PostCursor(usize);

impl Cursor for PostCursor {
    fn encode(&self) -> String {
        format!("post:{}", self.0)
    }

    fn decode(raw: &str) -> Result<Self, RelayError> {
        let index = raw
            .strip_prefix("post:")
            .ok_or_else(|| RelayError::InvalidCursor("expected `post:<index>`".to_owned()))?
            .parse::<usize>()
            .map_err(|err| RelayError::InvalidCursor(err.to_string()))?;
        Ok(Self(index))
    }
}

#[derive(Clone)]
struct UserRow {
    local_id: String,
    name: String,
}

#[derive(Clone)]
struct PostRow {
    local_id: String,
    author_id: String,
    title: String,
}

struct Store {
    users: Vec<UserRow>,
    posts: Vec<PostRow>,
    post_batch_calls: AtomicUsize,
    node_batch_calls: AtomicUsize,
}

impl Store {
    fn sample() -> Arc<Self> {
        Arc::new(Self {
            users: vec![
                UserRow {
                    local_id: "u1".into(),
                    name: "Alice".into(),
                },
                UserRow {
                    local_id: "u2".into(),
                    name: "Bob".into(),
                },
                UserRow {
                    local_id: "u3".into(),
                    name: "Carol".into(),
                },
            ],
            posts: vec![
                PostRow {
                    local_id: "p1".into(),
                    author_id: "u1".into(),
                    title: "Alice #1".into(),
                },
                PostRow {
                    local_id: "p2".into(),
                    author_id: "u1".into(),
                    title: "Alice #2".into(),
                },
                PostRow {
                    local_id: "p3".into(),
                    author_id: "u1".into(),
                    title: "Alice #3".into(),
                },
                PostRow {
                    local_id: "p4".into(),
                    author_id: "u2".into(),
                    title: "Bob #1".into(),
                },
            ],
            post_batch_calls: AtomicUsize::new(0),
            node_batch_calls: AtomicUsize::new(0),
        })
    }
}

struct PostsByAuthorBatcher {
    store: Arc<Store>,
}

impl BatchFn<(String, Direction), Result<Connection<PostRow>, String>> for PostsByAuthorBatcher {
    async fn load(
        &mut self,
        keys: &[(String, Direction)],
    ) -> HashMap<(String, Direction), Result<Connection<PostRow>, String>> {
        self.store.post_batch_calls.fetch_add(1, Ordering::SeqCst);
        let mut out = HashMap::with_capacity(keys.len());
        for key in keys {
            let (author_id, direction) = key;
            let limit = direction.effective_limit(10, 50);
            let fetch = direction.fetch_limit(10, 50);
            let author_posts: Vec<(usize, &PostRow)> = self
                .store
                .posts
                .iter()
                .filter(|post| post.author_id == *author_id)
                .enumerate()
                .collect();
            let result = match direction {
                Direction::Forward { after, .. } => {
                    let start = match after.as_deref() {
                        Some(raw) => match PostCursor::decode(raw) {
                            Ok(cursor) => cursor.0 + 1,
                            Err(err) => {
                                out.insert(key.clone(), Err(err.to_string()));
                                continue;
                            }
                        },
                        None => 0,
                    };
                    let edges = author_posts
                        .into_iter()
                        .skip(start)
                        .take(fetch)
                        .map(|(idx, row)| Edge::new(PostCursor(idx).encode(), row.clone()))
                        .collect();
                    Ok(Connection::from_keyset(direction, edges, limit))
                }
                Direction::Backward { before, .. } => {
                    let end = match before.as_deref() {
                        Some(raw) => match PostCursor::decode(raw) {
                            Ok(cursor) => cursor.0,
                            Err(err) => {
                                out.insert(key.clone(), Err(err.to_string()));
                                continue;
                            }
                        },
                        None => author_posts.len(),
                    };
                    let edges = author_posts
                        .into_iter()
                        .take(end)
                        .rev()
                        .take(fetch)
                        .map(|(idx, row)| Edge::new(PostCursor(idx).encode(), row.clone()))
                        .collect();
                    Ok(Connection::from_keyset(direction, edges, limit))
                }
            };
            out.insert(key.clone(), result);
        }
        out
    }
}

#[derive(Clone)]
enum NodeRow {
    User(UserRow),
    Post(PostRow),
}

struct NodeBatcher {
    store: Arc<Store>,
}

impl BatchFn<GlobalId, Option<NodeRow>> for NodeBatcher {
    async fn load(&mut self, keys: &[GlobalId]) -> HashMap<GlobalId, Option<NodeRow>> {
        self.store.node_batch_calls.fetch_add(1, Ordering::SeqCst);
        let mut out = HashMap::with_capacity(keys.len());
        for gid in keys {
            let found = match gid.type_name() {
                "User" => self
                    .store
                    .users
                    .iter()
                    .find(|u| u.local_id == gid.local_id())
                    .cloned()
                    .map(NodeRow::User),
                "Post" => self
                    .store
                    .posts
                    .iter()
                    .find(|p| p.local_id == gid.local_id())
                    .cloned()
                    .map(NodeRow::Post),
                _ => None,
            };
            out.insert(gid.clone(), found);
        }
        out
    }
}

struct Context {
    store: Arc<Store>,
    posts_by_author:
        Loader<(String, Direction), Result<Connection<PostRow>, String>, PostsByAuthorBatcher>,
    nodes: Loader<GlobalId, Option<NodeRow>, NodeBatcher>,
}

impl Context {
    fn new(store: Arc<Store>) -> Self {
        Self {
            posts_by_author: Loader::new(PostsByAuthorBatcher {
                store: Arc::clone(&store),
            }),
            nodes: Loader::new(NodeBatcher {
                store: Arc::clone(&store),
            }),
            store,
        }
    }
}

fn parse_direction(arguments: &JsonMap) -> Result<Direction, ResolverError> {
    let first = arguments
        .get("first")
        .and_then(|v| v.as_i64())
        .map(|v| i32::try_from(v).map_err(|_| ResolverError::new("first out of range")))
        .transpose()?;
    let after = arguments
        .get("after")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let last = arguments
        .get("last")
        .and_then(|v| v.as_i64())
        .map(|v| i32::try_from(v).map_err(|_| ResolverError::new("last out of range")))
        .transpose()?;
    let before = arguments
        .get("before")
        .and_then(|v| v.as_str())
        .map(str::to_owned);

    Ok(PaginationArgs::new()
        .first(first)
        .after(after)
        .last(last)
        .before(before)
        .validate()?
        .into_direction()?)
}

struct PageInfoObject(PageInfo);
impl ResolvedObject<Context> for PageInfoObject {
    fn type_name(&self) -> &'static str {
        "PageInfo"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "hasPreviousPage" => Ok(ResolvedValue::Json(JsonValue::Bool(
                    self.0.has_previous_page,
                ))),
                "hasNextPage" => Ok(ResolvedValue::Json(JsonValue::Bool(self.0.has_next_page))),
                "startCursor" => Ok(ResolvedValue::Json(
                    self.0
                        .start_cursor
                        .as_deref()
                        .map(JsonValue::from)
                        .unwrap_or(JsonValue::Null),
                )),
                "endCursor" => Ok(ResolvedValue::Json(
                    self.0
                        .end_cursor
                        .as_deref()
                        .map(JsonValue::from)
                        .unwrap_or(JsonValue::Null),
                )),
                other => Err(ResolverError::new(format!(
                    "unknown PageInfo field {other}"
                ))),
            }
        })
    }
}

struct PostObject(PostRow);
impl ResolvedObject<Context> for PostObject {
    fn type_name(&self) -> &'static str {
        "Post"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "id" => {
                    let gid = GlobalId::new("Post", &self.0.local_id)?;
                    Ok(ResolvedValue::Json(JsonValue::from(gid.encode().as_str())))
                }
                "title" => Ok(ResolvedValue::Json(JsonValue::from(self.0.title.as_str()))),
                other => Err(ResolverError::new(format!("unknown Post field {other}"))),
            }
        })
    }
}

struct PostEdgeObject(Edge<PostRow>);
impl ResolvedObject<Context> for PostEdgeObject {
    fn type_name(&self) -> &'static str {
        "PostEdge"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "cursor" => Ok(ResolvedValue::Json(JsonValue::from(self.0.cursor.as_str()))),
                "node" => Ok(ResolvedValue::Object(Box::new(PostObject(
                    self.0.node.clone(),
                )))),
                other => Err(ResolverError::new(format!(
                    "unknown PostEdge field {other}"
                ))),
            }
        })
    }
}

struct PostConnectionObject(Connection<PostRow>);
impl ResolvedObject<Context> for PostConnectionObject {
    fn type_name(&self) -> &'static str {
        "PostConnection"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "edges" => Ok(ResolvedValue::List(
                    self.0
                        .edges
                        .iter()
                        .cloned()
                        .map(|e| ResolvedValue::Object(Box::new(PostEdgeObject(e))))
                        .collect(),
                )),
                "pageInfo" => Ok(ResolvedValue::Object(Box::new(PageInfoObject(
                    self.0.page_info.clone(),
                )))),
                other => Err(ResolverError::new(format!(
                    "unknown PostConnection field {other}"
                ))),
            }
        })
    }
}

struct UserObject(UserRow);
impl ResolvedObject<Context> for UserObject {
    fn type_name(&self) -> &'static str {
        "User"
    }
    fn resolve<'a>(
        &'a self,
        context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "id" => {
                    let gid = GlobalId::new("User", &self.0.local_id)?;
                    Ok(ResolvedValue::Json(JsonValue::from(gid.encode().as_str())))
                }
                "name" => Ok(ResolvedValue::Json(JsonValue::from(self.0.name.as_str()))),
                "posts" => {
                    let direction = parse_direction(arguments)?;
                    let conn = context
                        .posts_by_author
                        .try_load((self.0.local_id.clone(), direction))
                        .await
                        .map_err(|_| ResolverError::new("failed to load posts"))?
                        .map_err(ResolverError::new)?;
                    Ok(ResolvedValue::Object(Box::new(PostConnectionObject(conn))))
                }
                other => Err(ResolverError::new(format!("unknown User field {other}"))),
            }
        })
    }
}

struct UserEdgeObject(Edge<UserRow>);
impl ResolvedObject<Context> for UserEdgeObject {
    fn type_name(&self) -> &'static str {
        "UserEdge"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "cursor" => Ok(ResolvedValue::Json(JsonValue::from(self.0.cursor.as_str()))),
                "node" => Ok(ResolvedValue::Object(Box::new(UserObject(
                    self.0.node.clone(),
                )))),
                other => Err(ResolverError::new(format!(
                    "unknown UserEdge field {other}"
                ))),
            }
        })
    }
}

struct UserConnectionObject(Connection<UserRow>);
impl ResolvedObject<Context> for UserConnectionObject {
    fn type_name(&self) -> &'static str {
        "UserConnection"
    }
    fn resolve<'a>(
        &'a self,
        _context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Pin<Box<dyn Future<Output = Result<ResolvedValue<Context>, ResolverError>> + Send + 'a>>
    {
        Box::pin(async move {
            match coordinate.field {
                "edges" => Ok(ResolvedValue::List(
                    self.0
                        .edges
                        .iter()
                        .cloned()
                        .map(|e| ResolvedValue::Object(Box::new(UserEdgeObject(e))))
                        .collect(),
                )),
                "pageInfo" => Ok(ResolvedValue::Object(Box::new(PageInfoObject(
                    self.0.page_info.clone(),
                )))),
                other => Err(ResolverError::new(format!(
                    "unknown UserConnection field {other}"
                ))),
            }
        })
    }
}

struct RelayDispatcher;
impl Dispatcher<Context> for RelayDispatcher {
    async fn resolve<'a>(
        &'a self,
        context: &'a Context,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<Context>, ResolverError> {
        match (coordinate.parent_type, coordinate.field) {
            ("Query", "users") => {
                let direction = parse_direction(arguments)?;
                let limit = direction.effective_limit(10, 50);
                let fetch = direction.fetch_limit(10, 50);
                let edges: Vec<Edge<UserRow>> = context
                    .store
                    .users
                    .iter()
                    .enumerate()
                    .take(fetch)
                    .map(|(i, row)| Edge::new(format!("user:{i}"), row.clone()))
                    .collect();
                let conn = Connection::from_keyset(&direction, edges, limit);
                Ok(ResolvedValue::Object(Box::new(UserConnectionObject(conn))))
            }
            ("Query", "node") => {
                let raw_id = arguments
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ResolverError::new("missing id"))?;
                let gid = GlobalId::decode(raw_id)?;
                let node = context
                    .nodes
                    .try_load(gid)
                    .await
                    .map_err(|_| ResolverError::new("node lookup failed"))?;
                Ok(match node {
                    Some(NodeRow::User(u)) => ResolvedValue::Object(Box::new(UserObject(u))),
                    Some(NodeRow::Post(p)) => ResolvedValue::Object(Box::new(PostObject(p))),
                    None => ResolvedValue::Json(JsonValue::Null),
                })
            }
            ("Query", "nodes") => {
                let ids = arguments
                    .get("ids")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| ResolverError::new("missing ids"))?;
                let mut gids = Vec::with_capacity(ids.len());
                for value in ids {
                    let raw = value
                        .as_str()
                        .ok_or_else(|| ResolverError::new("id must be a string"))?;
                    gids.push(GlobalId::decode(raw)?);
                }
                let loaded = context.nodes.load_many(gids.clone()).await;
                let items = gids
                    .into_iter()
                    .map(|gid| match loaded.get(&gid).and_then(|v| v.clone()) {
                        Some(NodeRow::User(u)) => ResolvedValue::Object(Box::new(UserObject(u))),
                        Some(NodeRow::Post(p)) => ResolvedValue::Object(Box::new(PostObject(p))),
                        None => ResolvedValue::Json(JsonValue::Null),
                    })
                    .collect();
                Ok(ResolvedValue::List(items))
            }
            (parent, field) => Err(ResolverError::new(format!(
                "unknown field {parent}.{field}"
            ))),
        }
    }
}

#[tokio::test]
async fn nested_relay_connections_batch_in_one_windowed_query_and_resolve_global_ids() {
    let schema = Schema::parse_and_validate(SDL, "relay.graphql").unwrap();
    let store = Store::sample();
    let context = Context::new(Arc::clone(&store));

    let query = r#"
        {
            users(first: 2) {
                edges {
                    cursor
                    node {
                        id
                        name
                        posts(first: 2) {
                            edges {
                                cursor
                                node { id title }
                            }
                            pageInfo { hasNextPage endCursor }
                        }
                    }
                }
                pageInfo { hasNextPage endCursor }
            }
            node(id: "User:u1") {
                id
                ... on User { name }
            }
            nodes(ids: ["User:u1", "Post:p2", "User:missing"]) {
                id
                ... on User { name }
                ... on Post { title }
            }
        }
    "#;

    let response = serde_json::to_value(
        execute(&schema, &Request::new(query), &RelayDispatcher, &context).await,
    )
    .unwrap();
    assert_eq!(
        store.post_batch_calls.load(Ordering::SeqCst),
        1,
        "nested per-parent posts connections must batch into a single loader call"
    );
    assert_eq!(
        response,
        serde_json::json!({
            "data": {
                "users": {
                    "edges": [
                        {
                            "cursor": "user:0",
                            "node": {
                                "id": "User:u1",
                                "name": "Alice",
                                "posts": {
                                    "edges": [
                                        { "cursor": "post:0", "node": { "id": "Post:p1", "title": "Alice #1" } },
                                        { "cursor": "post:1", "node": { "id": "Post:p2", "title": "Alice #2" } }
                                    ],
                                    "pageInfo": { "hasNextPage": true, "endCursor": "post:1" }
                                }
                            }
                        },
                        {
                            "cursor": "user:1",
                            "node": {
                                "id": "User:u2",
                                "name": "Bob",
                                "posts": {
                                    "edges": [
                                        { "cursor": "post:0", "node": { "id": "Post:p4", "title": "Bob #1" } }
                                    ],
                                    "pageInfo": { "hasNextPage": false, "endCursor": "post:0" }
                                }
                            }
                        }
                    ],
                    "pageInfo": { "hasNextPage": true, "endCursor": "user:1" }
                },
                "node": { "id": "User:u1", "name": "Alice" },
                "nodes": [
                    { "id": "User:u1", "name": "Alice" },
                    { "id": "Post:p2", "title": "Alice #2" },
                    null
                ]
            }
        })
    );
}

#[tokio::test]
async fn relay_validation_errors_surface_as_graphql_errors() {
    let schema = Schema::parse_and_validate(SDL, "relay.graphql").unwrap();
    let store = Store::sample();
    let context = Context::new(Arc::clone(&store));

    let response = serde_json::to_value(
        execute(
            &schema,
            &Request::new("{ users(first: -1) { pageInfo { hasNextPage } } }"),
            &RelayDispatcher,
            &context,
        )
        .await,
    )
    .unwrap();
    assert!(response["errors"].as_array().is_some_and(|e| !e.is_empty()));
    assert!(
        response["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("must not be negative")
    );

    let bad_id = serde_json::to_value(
        execute(
            &schema,
            &Request::new("{ node(id: \"not-a-global-id\") { id } }"),
            &RelayDispatcher,
            &context,
        )
        .await,
    )
    .unwrap();
    assert!(bad_id["errors"].as_array().is_some_and(|e| !e.is_empty()));
    assert!(
        bad_id["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("invalid global ID")
    );
}
