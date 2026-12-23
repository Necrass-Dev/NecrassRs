use std::pin::Pin;
use std::sync::Mutex;

use futures::StreamExt;
use necrassrs::{
    Dispatcher, ExecutionOptions, FieldCoordinate, JsonMap, JsonValue, Request, ResolvedObject,
    ResolvedValue, ResolverError, ScalarLiteralMap, Schema, Selection, SourceEvent, SourceStream,
    execute, subscribe_with_options,
};
use serde_json::json;

#[allow(non_snake_case)]
mod fields {
    use necrassrs::{Field, FieldMarker};

    macro_rules! marker {
        ($parent:ident, $name:ident) => {
            #[allow(non_camel_case_types)]
            pub struct $name;
            impl FieldMarker for $name {
                const PARENT_TYPE: &'static str = stringify!($parent);
                const NAME: &'static str = stringify!($name);
            }
        };
    }

    pub mod Operator {
        use super::*;
        marker!(Operator, id);
        marker!(Operator, codename);
        marker!(Operator, badge);
        impl Field for badge {
            type Args = ();
        }
    }

    pub mod Droid {
        use super::*;
        marker!(Droid, id);
        marker!(Droid, model);
    }
}

#[derive(Default)]
struct Recorder {
    selections: Mutex<Vec<(String, Selection)>>,
}

impl Recorder {
    fn push(&self, coord: FieldCoordinate<'_>, selection: &Selection) {
        self.selections.lock().unwrap().push((
            format!("{}.{}", coord.parent_type, coord.field),
            selection.clone(),
        ));
    }

    fn selection_for(&self, coord: &str) -> Selection {
        self.selections
            .lock()
            .unwrap()
            .iter()
            .find(|(key, _)| key == coord)
            .map(|(_, sel)| sel.clone())
            .unwrap_or_else(|| panic!("missing selection for {coord}"))
    }
}

struct StubObject {
    ty: &'static str,
}

impl ResolvedObject<Recorder> for StubObject {
    fn type_name(&self) -> &'static str {
        self.ty
    }

    fn resolve<'a>(
        &'a self,
        context: &'a Recorder,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<ResolvedValue<Recorder>, ResolverError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let literals = ScalarLiteralMap::new();
            let selection = Selection::empty();
            self.resolve_with_selection(context, coordinate, arguments, &literals, &selection)
                .await
        })
    }

    fn resolve_with_selection<'a>(
        &'a self,
        context: &'a Recorder,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
        _argument_literals: &'a ScalarLiteralMap,
        selection: &'a Selection,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<ResolvedValue<Recorder>, ResolverError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            context.push(coordinate, selection);
            match (self.ty, coordinate.field) {
                ("Department", "lead") => Ok(ResolvedValue::Object(Box::new(StubObject {
                    ty: "Operator",
                }))),
                _ => Ok(ResolvedValue::Json(JsonValue::from("ok"))),
            }
        })
    }
}

struct TestDispatcher;

impl Dispatcher<Recorder> for TestDispatcher {
    async fn resolve<'a>(
        &'a self,
        _context: &'a Recorder,
        _coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<Recorder>, ResolverError> {
        unreachable!("executor must call resolve_with_selection")
    }

    async fn resolve_with_selection<'a>(
        &'a self,
        context: &'a Recorder,
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
        _argument_literals: &'a ScalarLiteralMap,
        selection: &'a Selection,
    ) -> Result<ResolvedValue<Recorder>, ResolverError> {
        context.push(coordinate, selection);
        match (coordinate.parent_type, coordinate.field) {
            ("Query", "operator") => Ok(ResolvedValue::Object(Box::new(StubObject {
                ty: "Operator",
            }))),
            ("Query", "operators") => Ok(ResolvedValue::List(vec![
                ResolvedValue::Object(Box::new(StubObject { ty: "Operator" })),
                ResolvedValue::Object(Box::new(StubObject { ty: "Operator" })),
            ])),
            ("Query", "node") => Ok(ResolvedValue::Object(Box::new(StubObject {
                ty: "Operator",
            }))),
            ("Query", "search") => Ok(ResolvedValue::List(vec![
                ResolvedValue::Object(Box::new(StubObject { ty: "Operator" })),
                ResolvedValue::Object(Box::new(StubObject { ty: "Droid" })),
            ])),
            ("Query", "department") => Ok(ResolvedValue::Object(Box::new(StubObject {
                ty: "Department",
            }))),
            _ => Ok(ResolvedValue::Json(JsonValue::from("ok"))),
        }
    }

    async fn resolve_event_stream_with_selection<'stream, 'call>(
        &'stream self,
        context: &'stream Recorder,
        coordinate: FieldCoordinate<'call>,
        _arguments: &'call JsonMap,
        _argument_literals: &'call ScalarLiteralMap,
        selection: &'call Selection,
    ) -> Result<SourceStream<'stream, ResolvedValue<Recorder>>, ResolverError>
    where
        'stream: 'call,
    {
        context.push(coordinate, selection);
        let event = SourceEvent::Value(ResolvedValue::Object(Box::new(StubObject {
            ty: "Operator",
        })));
        Ok(SourceStream::from_stream(futures::stream::iter(vec![
            event,
        ])))
    }
}

fn schema() -> necrassrs::Valid<Schema> {
    Schema::parse_and_validate(
        "
        interface Node { id: ID! }
        type Operator implements Node { id: ID! codename: String! badge(size: Int): String! }
        type Droid implements Node { id: ID! model: String! }
        union SearchResult = Operator | Droid
        type Department { lead: Operator! }
        type Query {
            operator: Operator
            operators: [Operator!]!
            node: Node
            search: [SearchResult!]!
            department: Department
        }
        type Subscription {
            operatorUpdated: Operator!
        }
        ",
        "schema.graphql",
    )
    .unwrap()
}

fn assert_send<F: std::future::Future + Send>(f: F) -> F {
    f
}

#[tokio::test]
async fn selection_handles_aliases_fragments_directives_variables_and_merged_fields() {
    let recorder = Recorder::default();
    let query = "
        query($withId: Boolean!, $skipBadge: Boolean!, $nullInclude: Boolean = true) {
            operator {
                first: id @include(if: $withId)
                second: id @include(if: $withId)
                ...OpFields
            }
            operator {
                badge(size: 2) @skip(if: $skipBadge)
                ... on Operator @include(if: $nullInclude) {
                    codename
                }
            }
        }
        fragment OpFields on Operator {
            ... on Node {
                third: id @include(if: $withId)
            }
        }
    ";
    let mut vars = JsonMap::new();
    vars.insert("withId", JsonValue::from(true));
    vars.insert("skipBadge", JsonValue::from(true));
    vars.insert("nullInclude", JsonValue::Null);
    let request = Request::new(query).with_variables(vars);

    let response = assert_send(execute(&schema(), &request, &TestDispatcher, &recorder)).await;
    let value = serde_json::to_value(response).unwrap();
    assert!(value.get("errors").is_none(), "{value}");

    let sel = recorder.selection_for("Query.operator");
    assert!(sel.contains::<fields::Operator::id>());
    assert!(!sel.contains::<fields::Operator::badge>());
    assert!(!sel.contains::<fields::Operator::codename>());
    assert!(!sel.contains::<fields::Droid::id>());
}

#[tokio::test]
async fn selection_distinguishes_concrete_types_for_interface_union_lists_and_nested_objects() {
    let recorder = Recorder::default();
    let query = "
        {
            operators { codename }
            node { ... on Operator { codename } ... on Droid { model } }
            search { ... on Node { id } ... on Droid { model } }
            department { lead { id } }
        }
    ";
    let response = execute(&schema(), &Request::new(query), &TestDispatcher, &recorder).await;
    let value = serde_json::to_value(response).unwrap();
    assert!(value.get("errors").is_none(), "{value}");

    let operators = recorder.selection_for("Query.operators");
    assert!(operators.contains::<fields::Operator::codename>());
    assert!(!operators.contains::<fields::Operator::id>());

    let node = recorder.selection_for("Query.node");
    assert!(node.contains::<fields::Operator::codename>());
    assert!(!node.contains::<fields::Operator::id>());
    assert!(node.contains::<fields::Droid::model>());
    assert!(!node.contains::<fields::Droid::id>());

    let search = recorder.selection_for("Query.search");
    assert!(search.contains::<fields::Operator::id>());
    assert!(search.contains::<fields::Droid::id>());
    assert!(search.contains::<fields::Droid::model>());
    assert!(!search.contains::<fields::Operator::codename>());

    // Nested lookahead is NOT exposed on Query.department; only immediate child fields.
    let dept = recorder.selection_for("Query.department");
    assert!(!dept.contains::<fields::Operator::id>());
    let lead = recorder.selection_for("Department.lead");
    assert!(lead.contains::<fields::Operator::id>());
    assert!(!lead.contains::<fields::Operator::codename>());
}

#[tokio::test]
async fn subscription_root_receives_child_selection_and_is_send() {
    let recorder = Recorder::default();
    let schema = schema();
    let request = Request::new("subscription { operatorUpdated { codename } }");
    let mut stream = assert_send(subscribe_with_options(
        &schema,
        &request,
        &TestDispatcher,
        &recorder,
        ExecutionOptions::default(),
    ))
    .await
    .unwrap_or_else(|_| panic!("subscription startup failed"));

    let event = stream.next().await.unwrap().unwrap();
    let value = serde_json::to_value(event).unwrap();
    assert_eq!(
        value,
        json!({ "data": { "operatorUpdated": { "codename": "ok" } } })
    );

    let sel = recorder.selection_for("Subscription.operatorUpdated");
    assert!(sel.contains::<fields::Operator::codename>());
    assert!(!sel.contains::<fields::Operator::id>());
}
