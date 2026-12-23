use std::pin::Pin;

use necrassrs::{
    Dispatcher, FieldCoordinate, Id, JsonMap, JsonValue, Request, ResolvedObject, ResolvedValue,
    ResolverError, ScalarLiteralMap, Schema, Selection, Stored, StoredValueRef, execute,
    read_stored_field, unselected_stored_field_error,
};
use serde_json::json;

struct Operator {
    id: Stored<Id>,
    codename: String,
    nickname: Stored<Option<String>>,
}

impl ResolvedObject<()> for Operator {
    fn type_name(&self) -> &'static str {
        "Operator"
    }

    fn resolve<'a>(
        &'a self,
        context: &'a (),
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> Pin<
        Box<dyn std::future::Future<Output = Result<ResolvedValue<()>, ResolverError>> + Send + 'a>,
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
        Box<dyn std::future::Future<Output = Result<ResolvedValue<()>, ResolverError>> + Send + 'a>,
    > {
        Box::pin(async move {
            match coordinate.field {
                "id" => match read_stored_field::<Id, _>(&self.id) {
                    StoredValueRef::Value(value) => {
                        Ok(ResolvedValue::Json(JsonValue::from(value.as_str())))
                    }
                    StoredValueRef::Error(error) => Err(error.clone()),
                    StoredValueRef::Unselected => {
                        Ok(unselected_stored_field_error("Operator", "id"))
                    }
                },
                "codename" => match read_stored_field::<String, _>(&self.codename) {
                    StoredValueRef::Value(value) => {
                        Ok(ResolvedValue::Json(JsonValue::from(value.as_str())))
                    }
                    StoredValueRef::Error(error) => Err(error.clone()),
                    StoredValueRef::Unselected => {
                        Ok(unselected_stored_field_error("Operator", "codename"))
                    }
                },
                "nickname" => match read_stored_field::<Option<String>, _>(&self.nickname) {
                    StoredValueRef::Value(Some(value)) => {
                        Ok(ResolvedValue::Json(JsonValue::from(value.as_str())))
                    }
                    StoredValueRef::Value(None) => Ok(ResolvedValue::Json(JsonValue::Null)),
                    StoredValueRef::Error(error) => Err(error.clone()),
                    StoredValueRef::Unselected => {
                        Ok(unselected_stored_field_error("Operator", "nickname"))
                    }
                },
                other => Err(ResolverError::new(format!("Unknown field {other}"))),
            }
        })
    }
}

struct TestDispatcher {
    make_operator: Box<dyn Fn() -> Operator + Send + Sync>,
}

impl Dispatcher<()> for TestDispatcher {
    async fn resolve<'a>(
        &'a self,
        _context: &'a (),
        coordinate: FieldCoordinate<'a>,
        _arguments: &'a JsonMap,
    ) -> Result<ResolvedValue<()>, ResolverError> {
        match (coordinate.parent_type, coordinate.field) {
            ("Query", "operator") => Ok(ResolvedValue::Object(Box::new((self.make_operator)()))),
            _ => Err(ResolverError::new("Unknown root field")),
        }
    }
}

fn schema() -> necrassrs::Valid<Schema> {
    Schema::parse_and_validate(
        "type Operator { id: ID! codename: String! nickname: String } type Query { operator: Operator }",
        "schema.graphql",
    )
    .unwrap()
}

#[test]
fn read_stored_field_handles_plain_and_wrapped_without_moving() {
    let plain = String::from("Reed");
    assert!(matches!(
        read_stored_field::<String, _>(&plain),
        StoredValueRef::Value(value) if value == "Reed"
    ));

    let error = ResolverError::new("unavailable").with_extension("code", "E_ID");
    let cloned = error.clone();
    assert_eq!(cloned.message(), "unavailable");
    assert_eq!(
        cloned.extensions().and_then(|map| map.get("code")),
        Some(&JsonValue::from("E_ID"))
    );

    let wrapped_error: Stored<Id> = Stored::Error(error);
    // Reading twice proves `&self` never moves the error out.
    for _ in 0..2 {
        assert!(matches!(
            read_stored_field::<Id, _>(&wrapped_error),
            StoredValueRef::Error(err) if err.message() == "unavailable"
        ));
    }

    let unselected: Stored<Id> = Stored::Unselected;
    assert!(matches!(
        read_stored_field::<Id, _>(&unselected),
        StoredValueRef::Unselected
    ));
}

#[tokio::test]
async fn stored_error_on_nullable_field_keeps_siblings_and_preserves_extensions() {
    let dispatcher = TestDispatcher {
        make_operator: Box::new(|| Operator {
            id: Stored::Value(Id::from("op-1")),
            codename: String::from("Reed"),
            nickname: Stored::Error(
                ResolverError::new("Nickname lookup failed").with_extension("code", "NICK_FAIL"),
            ),
        }),
    };

    let response = execute(
        &schema(),
        &Request::new("{ operator { id codename alias: nickname } }"),
        &dispatcher,
        &(),
    )
    .await;
    let value = serde_json::to_value(response).unwrap();
    assert_eq!(
        value["data"],
        json!({ "operator": { "id": "op-1", "codename": "Reed", "alias": null } })
    );
    assert_eq!(value["errors"][0]["message"], "Nickname lookup failed");
    assert_eq!(value["errors"][0]["path"], json!(["operator", "alias"]));
    assert_eq!(
        value["errors"][0]["extensions"],
        json!({ "code": "NICK_FAIL" })
    );
}

#[tokio::test]
async fn stored_error_on_non_null_field_propagates_null_with_extensions() {
    let dispatcher = TestDispatcher {
        make_operator: Box::new(|| Operator {
            id: Stored::Error(
                ResolverError::new("Operator id unavailable").with_extension("code", "ID_ERR"),
            ),
            codename: String::from("Reed"),
            nickname: Stored::Unselected,
        }),
    };

    let response = execute(
        &schema(),
        &Request::new("{ operator { id codename } }"),
        &dispatcher,
        &(),
    )
    .await;
    let value = serde_json::to_value(response).unwrap();
    assert_eq!(value["data"], json!({ "operator": null }));
    assert_eq!(value["errors"][0]["message"], "Operator id unavailable");
    assert_eq!(value["errors"][0]["path"], json!(["operator", "id"]));
    assert_eq!(
        value["errors"][0]["extensions"],
        json!({ "code": "ID_ERR" })
    );
}

#[tokio::test]
async fn stored_unselected_produces_field_error_without_panicking_for_nullable_and_non_null() {
    let dispatcher = TestDispatcher {
        make_operator: Box::new(|| Operator {
            id: Stored::Unselected,
            codename: String::from("Reed"),
            nickname: Stored::Unselected,
        }),
    };

    // Unselected fields that are not selected do not fail.
    let ok_response = execute(
        &schema(),
        &Request::new("{ operator { codename } }"),
        &dispatcher,
        &(),
    )
    .await;
    let ok_value = serde_json::to_value(ok_response).unwrap();
    assert_eq!(
        ok_value,
        json!({ "data": { "operator": { "codename": "Reed" } } })
    );

    // Unselected nullable field produces null + field error.
    let nullable_response = execute(
        &schema(),
        &Request::new("{ operator { codename nickname } }"),
        &dispatcher,
        &(),
    )
    .await;
    let nullable_value = serde_json::to_value(nullable_response).unwrap();
    assert_eq!(
        nullable_value["data"],
        json!({ "operator": { "codename": "Reed", "nickname": null } })
    );
    assert_eq!(
        nullable_value["errors"][0]["path"],
        json!(["operator", "nickname"])
    );
    assert!(
        nullable_value["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("did not provide")
    );

    // Unselected non-null field propagates null to nullable parent.
    let non_null_response = execute(
        &schema(),
        &Request::new("{ operator { id codename } }"),
        &dispatcher,
        &(),
    )
    .await;
    let non_null_value = serde_json::to_value(non_null_response).unwrap();
    assert_eq!(non_null_value["data"], json!({ "operator": null }));
    assert_eq!(
        non_null_value["errors"][0]["path"],
        json!(["operator", "id"])
    );
}
