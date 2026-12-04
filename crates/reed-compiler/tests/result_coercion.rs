//! Result coercion errors reach clients, so they must not echo the rejected resolver value.

use futures::future::BoxFuture;
use reed_compiler::resolvers::AsyncObjectValue;
use reed_compiler::resolvers::AsyncResolvedValue;
use reed_compiler::resolvers::Execution;
use reed_compiler::resolvers::FieldError;
use reed_compiler::resolvers::ObjectValue;
use reed_compiler::resolvers::ResolveInfo;
use reed_compiler::resolvers::ResolvedValue;
use reed_compiler::response::ExecutionResponse;
use reed_compiler::response::JsonValue;
use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;
use serde_json::json;

const SDL: &str = "
  enum Role { ADMIN USER }
  type Query {
    unknownEnum: Role
    objectEnum: Role
    stringInt: Int
    largeInt: Int
    listFloat: Float
    intString: String
    floatString: String
    stringBoolean: Boolean
    objectId: ID!
    validRole: Role
  }
";

const QUERY: &str = "{
  unknownEnum objectEnum stringInt largeInt listFloat
  intString floatString stringBoolean validRole
}";

const SECRET: &str = "secret-7f3a";

/// Each field returns a value of the wrong type that carries a secret.
fn resolve(field_name: &str) -> Option<JsonValue> {
    let value = match field_name {
        "unknownEnum" => json!(SECRET),
        "objectEnum" => json!({ "token": SECRET }),
        "stringInt" => json!(SECRET),
        // The digits are the secret here.
        "largeInt" => json!(7_300_000_001_i64),
        "listFloat" => json!([SECRET]),
        "intString" => json!(7_300_000_002_i64),
        "floatString" => json!(7_300_000.25),
        "stringBoolean" => json!(SECRET),
        "objectId" => json!({ "email": "a@example.com", "password_hash": SECRET }),
        "validRole" => json!("ADMIN"),
        _ => return None,
    };
    Some(value.into())
}

struct Query;

impl ObjectValue for Query {
    fn type_name(&self) -> &str {
        "Query"
    }

    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> Result<ResolvedValue<'a>, FieldError> {
        match resolve(info.field_name()) {
            Some(value) => Ok(ResolvedValue::leaf(value)),
            None => Err(self.unknown_field_error(info)),
        }
    }
}

struct AsyncQuery;

impl AsyncObjectValue for AsyncQuery {
    fn type_name(&self) -> &str {
        "Query"
    }

    fn resolve_field<'a>(
        &'a self,
        info: &'a ResolveInfo<'a>,
    ) -> BoxFuture<'a, Result<AsyncResolvedValue<'a>, FieldError>> {
        Box::pin(async move {
            match resolve(info.field_name()) {
                Some(value) => Ok(AsyncResolvedValue::leaf(value)),
                None => Err(self.unknown_field_error(info)),
            }
        })
    }
}

fn execute_sync(query: &str) -> ExecutionResponse {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let document = ExecutableDocument::parse_and_validate(&schema, query, "query.graphql").unwrap();
    Execution::new(&schema, &document)
        .execute_sync(&Query)
        .unwrap()
}

fn execute_async(query: &str) -> ExecutionResponse {
    let schema = Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
    let document = ExecutableDocument::parse_and_validate(&schema, query, "query.graphql").unwrap();
    futures::executor::block_on(Execution::new(&schema, &document).execute_async(&AsyncQuery))
        .unwrap()
}

fn assert_no_secret(response: &ExecutionResponse) {
    let serialized = serde_json::to_string(response).unwrap();
    for secret in [
        SECRET,
        "7300000001",
        "7300000002",
        "7300000.25",
        "a@example.com",
    ] {
        assert!(
            !serialized.contains(secret),
            "response leaks {secret}: {serialized}"
        );
    }
}

fn messages(response: &ExecutionResponse) -> Vec<&str> {
    response
        .errors
        .iter()
        .map(|error| error.message.as_str())
        .collect()
}

#[test]
fn leaf_errors_name_the_value_kind_without_the_value() {
    for response in [execute_sync(QUERY), execute_async(QUERY)] {
        assert_no_secret(&response);
        assert_eq!(
            messages(&response),
            [
                "resolver returned a string that is not a value of enum Role",
                "resolver returned an object, expected enum Role",
                "resolver returned a string, expected Int",
                "resolver returned an integer which overflows Int",
                "resolver returned a list, expected Float",
                "resolver returned an integer, expected String",
                "resolver returned a float, expected String",
                "resolver returned a string, expected Boolean",
            ]
        );
        let data = serde_json::to_value(&response.data).unwrap();
        assert_eq!(data["validRole"], "ADMIN");
        assert_eq!(data["unknownEnum"], serde_json::Value::Null);
    }
}

#[test]
fn propagated_non_null_errors_do_not_leak_the_value() {
    for response in [execute_sync("{ objectId }"), execute_async("{ objectId }")] {
        assert_no_secret(&response);
        assert_eq!(
            messages(&response),
            ["resolver returned an object, expected ID"]
        );
        assert!(response.data.is_none());
    }
}
