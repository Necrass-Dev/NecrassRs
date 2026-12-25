use std::fs;
use std::path::Path;
use std::process::Command;

use super::{Consumer, assert_success};

const EMPTY_MAIN: &str = r#"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;
fn main() {}
"#;

fn write_builder_build_rs(consumer: &Consumer, body: &str) {
    fs::write(
        consumer.directory.join("build.rs"),
        format!(
            r#"fn main() -> Result<(), Box<dyn std::error::Error>> {{
    println!("cargo::rerun-if-changed=build.rs");
    let result = {body};
    if let Err(error) = result {{
        match error {{
            necrassrs_build::BuildError::Codegen(error) => {{
                let mut report = String::new();
                miette::NarratableReportHandler::new().render_report(&mut report, &error)?;
                eprintln!("{{report}}");
            }}
            error => eprintln!("{{error}}"),
        }}
        std::process::exit(1);
    }}
    Ok(())
}}"#
        ),
    )
    .unwrap();
}

fn run_consumer_binary(consumer: &Consumer) -> String {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO"))
        .current_dir(&consumer.directory)
        .env("NO_COLOR", "1")
        .env("CARGO_TERM_COLOR", "never")
        .args(["run", "--offline", "--quiet", "--target-dir"])
        .arg(workspace.join("target/cargo-consumer"))
        .output()
        .expect("Cargo run must succeed");
    assert!(
        output.status.success(),
        "consumer binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn builder_rejects_invalid_directive_configuration() {
    let dir = std::env::temp_dir().join(format!("necrassrs-dir-cfg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("schema.graphql"), "type Query { ok: Boolean! }").unwrap();

    let err = necrassrs_build::Builder::new(&dir)
        .annotation_directive("@tag")
        .build()
        .unwrap_err();
    assert!(err.to_string().contains("@tag"));

    let err = necrassrs_build::Builder::new(&dir)
        .annotation_directive("deprecated")
        .build()
        .unwrap_err();
    assert!(err.to_string().contains("deprecated"));

    let err = necrassrs_build::Builder::new(&dir)
        .annotation_directive("dup")
        .codegen_directive("dup")
        .build()
        .unwrap_err();
    assert!(err.to_string().contains("dup"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn annotation_and_codegen_directives_keep_dispatcher_compat_and_filter_sdl() {
    let sdl = r#"
directive @tag(name: String!) on FIELD_DEFINITION | OBJECT
directive @batch(max: Int = 50) on FIELD_DEFINITION

type Query @tag(name: "root") {
  hello: String! @tag(name: "public") @batch(max: 10)
}
"#;
    let consumer = Consumer::new(sdl);
    write_builder_build_rs(
        &consumer,
        r#"necrassrs_build::Builder::new("schema").annotation_directive("tag").codegen_directive("batch").build()"#,
    );
    consumer.bootstrap();
    assert!(
        !consumer
            .directory
            .join("src/resolvers/directives.rs")
            .exists()
    );
    consumer.implement("hello", "world");

    fs::write(
        consumer.directory.join("src/main.rs"),
        r#"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;

fn main() {
    assert!(generated::SDL.contains("@tag"));
    assert!(!generated::SDL.contains("@batch"));
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(resolvers::Query);
    let req = necrassrs::Request::new("{ hello __schema { directives { name } } }");
    let res = futures::executor::block_on(necrassrs::execute(&schema, &req, &dispatcher, &()));
    let json = serde_json::to_value(&res).unwrap();
    assert_eq!(json["data"]["hello"], "world");
    let names: Vec<&str> = json["data"]["__schema"]["directives"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"tag"));
    assert!(!names.contains(&"batch"));
    println!("OK");
}
"#,
    )
    .unwrap();

    assert_eq!(run_consumer_binary(&consumer).trim(), "OK");
}

#[test]
fn unconfigured_directive_on_unsupported_location_fails_build() {
    let sdl = r#"
directive @secret on OBJECT
type Query @secret {
  hello: String!
}
"#;
    let consumer = Consumer::new(sdl);
    let build = consumer.build();
    assert!(
        !build.status.success(),
        "unsupported directive location must fail build"
    );
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(
        stderr.contains("@secret"),
        "expected @secret diagnostic, got:\n{stderr}"
    );
}

#[test]
fn runtime_field_directives_bootstrap_sync_and_execute_end_to_end() {
    let sdl = r#"
directive @hasRole(role: Role!) on FIELD_DEFINITION
directive @audit(label: String!) on FIELD_DEFINITION
directive @uppercase on FIELD_DEFINITION
directive @batch on FIELD_DEFINITION

enum Role {
  USER
  ADMIN
}

type User {
  name: String! @audit(label: "name") @uppercase
  salary: Int! @hasRole(role: ADMIN)
  secretNote(prefix: String!): String! @audit(label: "note") @hasRole(role: ADMIN)
}

type Query {
  user: User! @audit(label: "q") @hasRole(role: USER) @batch
}

type Subscription {
  events(channel: String!): String! @audit(label: "sub") @hasRole(role: ADMIN)
}
"#;
    let consumer = Consumer::new(sdl);
    write_builder_build_rs(
        &consumer,
        r#"necrassrs_build::Builder::new("schema").codegen_directive("batch").build()"#,
    );

    // First build must scaffold src/resolvers/directives.rs and compile cleanly.
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();
    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    assert!(
        directives_path.is_file(),
        "src/resolvers/directives.rs must be created"
    );

    // Replace directives.rs and resolvers.rs with real implementations.
    fs::write(
        &directives_path,
        r#"use crate::AppContext;
use crate::generated::directives;
use crate::generated::types::Role;

pub struct Audit;
impl<F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<directives::audit, F, AppContext, O> for Audit
{
    async fn around<'a>(
        &'a self,
        context: &'a AppContext,
        args: &'a <directives::audit as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        context.record(format!("audit:{}:before", args.label));
        let res = next.run().await;
        context.record(format!("audit:{}:after", args.label));
        res
    }
}

pub struct HasRole;
impl<F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<directives::hasRole, F, AppContext, O> for HasRole
{
    async fn around<'a>(
        &'a self,
        context: &'a AppContext,
        args: &'a <directives::hasRole as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        let required = match args.role {
            Role::USER => "USER",
            Role::ADMIN => "ADMIN",
        };
        context.record(format!("hasRole:{}.{}:check", F::PARENT_TYPE, F::NAME));
        if !context.has_role(required) {
            return Err(necrassrs::ResolverError::new(format!("Missing role {required}"))
                .with_extension("code", "FORBIDDEN"));
        }
        next.run().await
    }
}

pub struct Uppercase;
impl<F: necrassrs::FieldMarker + 'static>
    necrassrs::FieldDirective<directives::uppercase, F, AppContext, String> for Uppercase
{
    async fn around<'a>(
        &'a self,
        _context: &'a AppContext,
        _args: &'a <directives::uppercase as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, String>,
    ) -> Result<String, necrassrs::ResolverError> {
        Ok(next.run().await?.to_uppercase())
    }
}
"#,
    )
    .unwrap();

    fs::write(
        consumer.resolvers(),
        r#"pub mod directives;

use crate::AppContext;

pub struct Query;
pub struct Subscription;
pub struct User {
    pub name: String,
    pub salary: necrassrs::Stored<i32>,
}

impl crate::generated::resolvers::QueryResolver<AppContext> for self::Query {}
impl crate::generated::resolvers::SubscriptionResolver<AppContext> for self::Subscription {}

impl necrassrs::Resolver<crate::generated::fields::Query::user, AppContext> for self::Query {
    type Output = self::User;
    async fn resolve<'a>(
        &'a self,
        context: &'a AppContext,
        _args: crate::generated::types::Query::user::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        context.record("resolve:Query.user");
        Ok(User {
            name: "sherry".into(),
            salary: context.salary.clone(),
        })
    }
}

impl necrassrs::Resolver<crate::generated::fields::User::secretNote, AppContext> for self::User {
    type Output = String;
    async fn resolve<'a>(
        &'a self,
        context: &'a AppContext,
        args: crate::generated::types::User::secretNote::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        context.record("resolve:User.secretNote");
        Ok(format!("{}:classified", args.prefix))
    }
}

impl necrassrs::Subscriber<crate::generated::fields::Subscription::events, AppContext> for self::Subscription {
    type Output = String;
    async fn resolve<'a>(
        &'a self,
        context: &'a AppContext,
        args: crate::generated::types::Subscription::events::Args,
    ) -> Result<necrassrs::SourceStream<'a, Self::Output>, necrassrs::ResolverError> {
        context.record(format!("subscribe:{}", args.channel));
        Ok(necrassrs::SourceStream::from_stream(futures::stream::iter(vec![
            necrassrs::SourceEvent::Value(format!("evt:{}", args.channel)),
        ])))
    }
}
"#,
    )
    .unwrap();

    fs::write(
        consumer.directory.join("src/main.rs"),
        r#"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;

use futures::StreamExt;
use std::sync::Mutex;

pub struct AppContext {
    pub roles: Vec<String>,
    pub salary: necrassrs::Stored<i32>,
    pub log: Mutex<Vec<String>>,
}

impl AppContext {
    fn new(roles: &[&str], salary: necrassrs::Stored<i32>) -> Self {
        Self {
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            salary,
            log: Mutex::new(Vec::new()),
        }
    }
    pub fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r == role)
    }
    pub fn record(&self, entry: impl Into<String>) {
        self.log.lock().unwrap().push(entry.into());
    }
}

fn assert_send<T: Send>(v: T) -> T { v }

fn main() {
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        resolvers::Subscription,
        generated::dispatch::Directives {
            audit: resolvers::directives::Audit,
            hasRole: resolvers::directives::HasRole,
            uppercase: resolvers::directives::Uppercase,
        },
    );

    // 1. Authorized query + stored field + object resolver + introspection
    let ctx = AppContext::new(&["USER", "ADMIN"], necrassrs::Stored::Value(9000));
    let req = necrassrs::Request::new("{ user { name salary secretNote(prefix: \"top\") } __schema { directives { name } } }");
    let res = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req, &dispatcher, &ctx)));
    let json = serde_json::to_value(&res).unwrap();
    assert_eq!(json["data"]["user"]["name"], "SHERRY");
    assert_eq!(json["data"]["user"]["salary"], 9000);
    assert_eq!(json["data"]["user"]["secretNote"], "top:classified");
    assert!(json.get("errors").is_none());
    let dir_names: Vec<&str> = json["data"]["__schema"]["directives"]
        .as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect();
    assert!(dir_names.contains(&"hasRole"));
    assert!(dir_names.contains(&"audit"));
    assert!(!dir_names.contains(&"batch"));

    // 2. Stored field short-circuit before Unselected
    let ctx_deny = AppContext::new(&["USER"], necrassrs::Stored::Unselected);
    let req_sal = necrassrs::Request::new("{ user { salary } }");
    let res_sal = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req_sal, &dispatcher, &ctx_deny)));
    let json_sal = serde_json::to_value(&res_sal).unwrap();
    assert_eq!(json_sal["errors"][0]["message"], "Missing role ADMIN");
    assert_eq!(json_sal["errors"][0]["extensions"]["code"], "FORBIDDEN");

    // 3. Subscription authorized + unauthorized short-circuit
    let sub_req = necrassrs::Request::new("subscription { events(channel: \"news\") }");
    let ctx_sub_ok = AppContext::new(&["ADMIN"], necrassrs::Stored::Value(1));
    let mut stream = futures::executor::block_on(assert_send(necrassrs::subscribe(&schema, &sub_req, &dispatcher, &ctx_sub_ok))).ok().unwrap();
    let first = futures::executor::block_on(stream.next()).unwrap().unwrap();
    let json_ev = serde_json::to_value(&first).unwrap();
    assert_eq!(json_ev["data"]["events"], "evt:news");

    let ctx_sub_deny = AppContext::new(&["USER"], necrassrs::Stored::Value(1));
    let sub_err = futures::executor::block_on(assert_send(necrassrs::subscribe(&schema, &sub_req, &dispatcher, &ctx_sub_deny))).err().unwrap();
    let json_sub_err = serde_json::to_value(&sub_err).unwrap();
    assert_eq!(json_sub_err["errors"][0]["message"], "Missing role ADMIN");
    println!("E2E_OK");
}
"#,
    )
    .unwrap();

    assert_eq!(run_consumer_binary(&consumer).trim(), "E2E_OK");
}

#[test]
fn directives_sync_preserves_edited_body_and_rejects_removing_edited_directive() {
    let sdl_v1 = r#"
directive @audit on FIELD_DEFINITION
type Query { hello: String! @audit }
"#;
    let consumer = Consumer::new(sdl_v1);
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();
    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    let original = fs::read_to_string(&directives_path).unwrap();
    let edited = original.replace("unimplemented!()", "_next.run().await");
    fs::write(&directives_path, &edited).unwrap();

    // Adding a second directive preserves the edited Audit body.
    let sdl_v2 = r#"
directive @audit on FIELD_DEFINITION
directive @extra on FIELD_DEFINITION
type Query { hello: String! @audit @extra }
"#;
    consumer.schema(sdl_v2);
    let build_v2 = consumer.build();
    assert_success(&build_v2);
    let after_v2 = fs::read_to_string(&directives_path).unwrap();
    assert!(
        after_v2.contains("_next.run().await"),
        "edited body must be preserved"
    );
    assert!(
        after_v2.contains("pub struct Extra"),
        "new directive stub must be added"
    );

    // Removing untouched @extra succeeds and cleans up Extra.
    consumer.schema(sdl_v1);
    let build_v3 = consumer.build();
    assert_success(&build_v3);
    let after_v3 = fs::read_to_string(&directives_path).unwrap();
    assert!(!after_v3.contains("pub struct Extra"));
    assert!(after_v3.contains("_next.run().await"));

    // Removing edited @audit fails before writing.
    consumer.schema("type Query { hello: String! }");
    let build_v4 = consumer.build();
    assert!(
        !build_v4.status.success(),
        "removing edited directive must fail sync"
    );
    let after_v4 = fs::read_to_string(&directives_path).unwrap();
    assert!(after_v4.contains("_next.run().await"));
}

#[test]
fn unsupported_directive_output_type_fails_compile() {
    let sdl = r#"
directive @uppercase on FIELD_DEFINITION
type Query {
  count: Int! @uppercase
}
"#;
    let consumer = Consumer::new(sdl);
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();
    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    // Implement @uppercase only for String, NOT i32.
    fs::write(
        &directives_path,
        r#"pub struct Uppercase;
impl<C: Sync, F: necrassrs::FieldMarker + 'static>
    necrassrs::FieldDirective<crate::generated::directives::uppercase, F, C, String> for Uppercase
{
    async fn around<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::uppercase as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, String>,
    ) -> Result<String, necrassrs::ResolverError> {
        Ok(next.run().await?.to_uppercase())
    }
}
"#,
    )
    .unwrap();

    let build = consumer.build();
    assert_success(&build);
    // Wiring SchemaDispatcher in main.rs must fail to compile because Uppercase does not implement FieldDirective for i32.
    fs::write(
        consumer.directory.join("src/main.rs"),
        r#"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;
fn main() {
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        generated::dispatch::Directives { uppercase: resolvers::directives::Uppercase },
    );
    let req = necrassrs::Request::new("{ count }");
    let _ = futures::executor::block_on(necrassrs::execute(&schema, &req, &dispatcher, &()));
}
"#,
    )
    .unwrap();
    let fail_build = consumer.build();
    assert!(
        !fail_build.status.success(),
        "applying String-only directive to Int! must fail compile"
    );
}
