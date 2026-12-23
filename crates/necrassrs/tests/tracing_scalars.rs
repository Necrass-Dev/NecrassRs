use futures::StreamExt;
use necrassrs::{
    ExecutionOptions, Request, ResolvedValue, SourceEvent, execute_with_options,
    subscribe_with_options,
};
use opentelemetry::{Value, trace::SpanKind};
use serde_json::json;

#[path = "tracing/fixture.rs"]
pub mod fixture;
#[path = "tracing/support.rs"]
pub mod support;

use fixture::{Context, Events, Query, node, schema};
use support::{Capture, attr, child_of, one, send};

#[test]
fn scalar_tracing_is_opt_in() {
    assert!(!ExecutionOptions::default().trace_scalars);
}

#[tokio::test]
async fn scalar_opt_in_includes_wrapped_scalars_enums_and_abstract_object_fields() {
    let capture = Capture::default();
    let request = Request::new(
        "{ ping custom state scalars enums node { value } named { value } search { ... on Node { value } } __typename __schema { queryType { name } } }",
    );
    let response = capture
        .run(execute_with_options(
            &schema(),
            &request,
            &Query,
            &Context::default(),
            ExecutionOptions::default().trace_scalars(true),
        ))
        .await;
    let response = serde_json::to_value(response).unwrap();
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(
        response["data"]["search"],
        json!([{"value": 1}, {"value": 2}])
    );
    let spans = capture.spans();
    let mut fields: Vec<_> = spans
        .iter()
        .filter_map(|span| {
            attr(span, "necrassrs.graphql.field.path")
                .map(|path| (span.name.to_string(), path.to_string()))
        })
        .collect();
    fields.sort();
    let mut expected: Vec<_> = [
        ("Query.ping", "ping"),
        ("Query.custom", "custom"),
        ("Query.state", "state"),
        ("Query.scalars", "scalars"),
        ("Query.enums", "enums"),
        ("Query.node", "node"),
        ("Node.value", "node.value"),
        ("Query.named", "named"),
        ("Node.value", "named.value"),
        ("Query.search", "search"),
        ("Node.value", "search.0.value"),
        ("Node.value", "search.1.value"),
    ]
    .into_iter()
    .map(|(name, path)| (name.to_owned(), path.to_owned()))
    .collect();
    expected.sort();
    assert_eq!(
        fields, expected,
        "introspection and list-item-only spans remain excluded"
    );
    for field in spans
        .iter()
        .filter(|span| attr(span, "necrassrs.graphql.field.path").is_some())
    {
        assert_eq!(field.span_kind, SpanKind::Internal);
    }
}

#[tokio::test]
async fn opted_in_scalar_error_event_is_attached_once_to_its_field() {
    let capture = Capture::default();
    let response = capture
        .run(execute_with_options(
            &schema(),
            &Request::new("{ alias: fail }"),
            &Query,
            &Context::default(),
            ExecutionOptions::default().trace_scalars(true),
        ))
        .await;
    assert_eq!(
        serde_json::to_value(response).unwrap()["data"],
        json!({"alias": null})
    );
    let spans = capture.spans();
    let field = one(&spans, "Query.fail");
    assert_eq!(
        attr(field, "necrassrs.graphql.field.path"),
        Some(&Value::from("alias"))
    );
    assert_eq!(field.events.len(), 1);
    assert_eq!(spans.iter().map(|span| span.events.len()).sum::<usize>(), 1);
    child_of(field, one(&spans, "necrassrs.execute"));
}

#[tokio::test]
async fn subscription_scalar_option_applies_to_root_and_nested_event_fields() {
    for (document, value, root, leaf) in [
        (
            "subscription { scalar }",
            ResolvedValue::Json(7.into()),
            "Subscription.scalar",
            None,
        ),
        (
            "subscription { events { value } }",
            node(7),
            "Subscription.events",
            Some("Node.value"),
        ),
    ] {
        let capture = Capture::default();
        capture
            .run(async {
                let schema = schema();
                let context = Context::default();
                let dispatcher = Events::new(vec![SourceEvent::Value(value)]);
                let mut responses = send(
                    subscribe_with_options(
                        &schema,
                        &Request::new(document),
                        &dispatcher,
                        &context,
                        ExecutionOptions::default().trace_scalars(true),
                    )
                    .await
                    .unwrap_or_else(|_| panic!("startup failed")),
                );
                let response =
                    serde_json::to_value(responses.next().await.unwrap().unwrap()).unwrap();
                assert!(response.get("errors").is_none());
                assert!(responses.next().await.is_none());
            })
            .await;
        let spans = capture.spans();
        let field = one(&spans, root);
        child_of(field, one(&spans, "necrassrs.subscription.event"));
        if let Some(leaf) = leaf {
            child_of(one(&spans, leaf), field);
            assert_eq!(
                attr(one(&spans, leaf), "necrassrs.graphql.field.path"),
                Some(&Value::from("events.value"))
            );
        }
    }
}

#[tokio::test]
async fn stored_error_and_unselected_follow_scalar_span_policy_and_error_categories() {
    use necrassrs::{
        Dispatcher, FieldCoordinate, JsonMap, JsonValue, ResolvedObject, ResolverError,
        ScalarLiteralMap, Schema, Selection, Stored, StoredValueRef, read_stored_field,
        unselected_stored_field_error,
    };
    use std::pin::Pin;

    struct Op {
        id: Stored<necrassrs::Id>,
        nickname: Stored<Option<String>>,
    }

    impl ResolvedObject<()> for Op {
        fn type_name(&self) -> &'static str {
            "Operator"
        }

        fn resolve<'a>(
            &'a self,
            context: &'a (),
            coordinate: FieldCoordinate<'a>,
            arguments: &'a JsonMap,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = Result<ResolvedValue<()>, ResolverError>>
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
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
            _argument_literals: &'a ScalarLiteralMap,
            _selection: &'a Selection,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = Result<ResolvedValue<()>, ResolverError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                match coordinate.field {
                    "id" => match read_stored_field::<necrassrs::Id, _>(&self.id) {
                        StoredValueRef::Value(v) => {
                            Ok(ResolvedValue::Json(JsonValue::from(v.as_str())))
                        }
                        StoredValueRef::Error(e) => Err(e.clone()),
                        StoredValueRef::Unselected => {
                            Ok(unselected_stored_field_error("Operator", "id"))
                        }
                    },
                    "nickname" => match read_stored_field::<Option<String>, _>(&self.nickname) {
                        StoredValueRef::Value(Some(v)) => {
                            Ok(ResolvedValue::Json(JsonValue::from(v.as_str())))
                        }
                        StoredValueRef::Value(None) => Ok(ResolvedValue::Json(JsonValue::Null)),
                        StoredValueRef::Error(e) => Err(e.clone()),
                        StoredValueRef::Unselected => {
                            Ok(unselected_stored_field_error("Operator", "nickname"))
                        }
                    },
                    _ => Err(ResolverError::new("unknown")),
                }
            })
        }
    }

    struct Disp;
    impl Dispatcher<()> for Disp {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue<()>, ResolverError> {
            Ok(ResolvedValue::Object(Box::new(Op {
                id: Stored::Error(ResolverError::new("id failed")),
                nickname: Stored::Unselected,
            })))
        }
    }

    let schema = Schema::parse_and_validate(
        "type Operator { id: ID nickname: String } type Query { operator: Operator }",
        "schema.graphql",
    )
    .unwrap();

    // Default: trace_scalars = false -> no field spans for stored fields, events on Query.operator.
    let capture = Capture::default();
    let _ = capture
        .run(execute_with_options(
            &schema,
            &Request::new("{ operator { id nickname } }"),
            &Disp,
            &(),
            ExecutionOptions::default(),
        ))
        .await;
    let spans = capture.spans();
    assert!(
        !spans
            .iter()
            .any(|s| s.name == "Operator.id" || s.name == "Operator.nickname")
    );
    let parent = one(&spans, "Query.operator");
    let mut error_types: Vec<_> = parent
        .events
        .iter()
        .filter_map(|e| {
            e.attributes
                .iter()
                .find(|kv| kv.key.as_str() == "error.type")
                .map(|kv| kv.value.as_str().into_owned())
        })
        .collect();
    error_types.sort();
    assert_eq!(
        error_types,
        vec!["necrassrs.resolver_error", "necrassrs.result_error"]
    );

    // Opt-in: trace_scalars = true -> one span per stored field, each event attached to its span.
    let capture = Capture::default();
    let _ = capture
        .run(execute_with_options(
            &schema,
            &Request::new("{ operator { id nickname } }"),
            &Disp,
            &(),
            ExecutionOptions::default().trace_scalars(true),
        ))
        .await;
    let spans = capture.spans();
    let id_span = one(&spans, "Operator.id");
    let nick_span = one(&spans, "Operator.nickname");
    assert_eq!(id_span.events.len(), 1);
    assert_eq!(nick_span.events.len(), 1);
    assert!(id_span.events[0].attributes.iter().any(
        |kv| kv.key.as_str() == "error.type" && kv.value.as_str() == "necrassrs.resolver_error"
    ));
    assert!(
        nick_span.events[0]
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "error.type"
                && kv.value.as_str() == "necrassrs.result_error")
    );
}
