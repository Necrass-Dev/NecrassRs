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
directive @secret on ENUM
enum Role @secret {
  USER
}
type Query {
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
    let edited = original.replace("::core::unimplemented!()", "_next.run().await");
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

#[test]
fn input_directives_validate_normalize_and_run_before_field_directives() {
    let sdl = r#"
directive @trim on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
directive @maxLen(max: Int!) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
directive @fillMissing(fallback: String!) on ARGUMENT_DEFINITION
directive @audit(label: String!) on FIELD_DEFINITION

input ItemInput {
  name: String! @trim @maxLen(max: 5)
  child: ItemInput
}

type Query {
  submit(
    title: String! @trim
    note: String @fillMissing(fallback: "anon")
    items: [ItemInput!]!
  ): String! @audit(label: "submit")
}
"#;
    let consumer = Consumer::new(sdl);
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();

    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    assert!(directives_path.is_file());

    fs::write(
        &directives_path,
        r#"use crate::AppContext;
use crate::generated::directives;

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
        context.record(format!("field:{}", args.label));
        next.run().await
    }
}

pub struct Trim;
impl necrassrs::InputDirective<directives::trim, String, AppContext> for Trim {
    async fn apply<'a>(
        &'a self,
        context: &'a AppContext,
        _args: &'a <directives::trim as necrassrs::Directive>::Args,
        value: &'a mut String,
    ) -> Result<(), necrassrs::ResolverError> {
        context.record(format!("trim:{value}"));
        *value = value.trim().to_owned();
        Ok(())
    }
}

pub struct MaxLen;
impl necrassrs::InputDirective<directives::maxLen, String, AppContext> for MaxLen {
    async fn apply<'a>(
        &'a self,
        _context: &'a AppContext,
        args: &'a <directives::maxLen as necrassrs::Directive>::Args,
        value: &'a mut String,
    ) -> Result<(), necrassrs::ResolverError> {
        if value.len() > args.max as usize {
            return Err(necrassrs::ResolverError::new(format!("too long: max {}", args.max)));
        }
        Ok(())
    }
}

pub struct FillMissing;
impl necrassrs::InputDirective<directives::fillMissing, necrassrs::GraphQLInput<String>, AppContext> for FillMissing {
    async fn apply<'a>(
        &'a self,
        _context: &'a AppContext,
        args: &'a <directives::fillMissing as necrassrs::Directive>::Args,
        value: &'a mut necrassrs::GraphQLInput<String>,
    ) -> Result<(), necrassrs::ResolverError> {
        if matches!(value, necrassrs::GraphQLInput::Undefined) {
            *value = necrassrs::GraphQLInput::Value(args.fallback.clone());
        }
        Ok(())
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
impl crate::generated::resolvers::QueryResolver<AppContext> for self::Query {}

impl necrassrs::Resolver<crate::generated::fields::Query::submit, AppContext> for self::Query {
    type Output = String;
    async fn resolve<'a>(
        &'a self,
        context: &'a AppContext,
        args: crate::generated::types::Query::submit::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        context.record("resolver:submit");
        let note = match args.note {
            necrassrs::GraphQLInput::Undefined => "<undef>".to_owned(),
            necrassrs::GraphQLInput::Null => "<null>".to_owned(),
            necrassrs::GraphQLInput::Value(v) => v,
        };
        let names: Vec<String> = args.items.iter().map(|i| {
            match &i.child {
                necrassrs::GraphQLInput::Value(c) => format!("{}/{}", i.name, c.name),
                _ => i.name.clone(),
            }
        }).collect();
        Ok(format!("{}|{}|{}", args.title, note, names.join(",")))
    }
}
"#,
    )
    .unwrap();

    fs::write(
        consumer.directory.join("src/main.rs"),
        r##"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;

use std::sync::Mutex;

pub struct AppContext {
    pub log: Mutex<Vec<String>>,
}
impl AppContext {
    fn new() -> Self { Self { log: Mutex::new(Vec::new()) } }
    pub fn record(&self, s: impl Into<String>) { self.log.lock().unwrap().push(s.into()); }
}
fn assert_send<T: Send>(v: T) -> T { v }

fn main() {
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        generated::dispatch::Directives {
            audit: resolvers::directives::Audit,
            fillMissing: resolvers::directives::FillMissing,
            maxLen: resolvers::directives::MaxLen,
            trim: resolvers::directives::Trim,
        },
    );

    // 1. Normalization + Undefined fill + nested recursive InputObject + ordering before FieldDirective
    let ctx1 = AppContext::new();
    let req1 = necrassrs::Request::new(r#"{ submit(title: "  hi  ", items: [{ name: "  ok  ", child: { name: "  sub  " } }]) }"#);
    let res1 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req1, &dispatcher, &ctx1)));
    let j1 = serde_json::to_value(&res1).unwrap();
    assert_eq!(j1["data"]["submit"], "hi|anon|ok/sub");
    let log1 = ctx1.log.lock().unwrap().clone();
    let field_pos = log1.iter().position(|e| e == "field:submit").unwrap();
    let resolver_pos = log1.iter().position(|e| e == "resolver:submit").unwrap();
    assert!(field_pos > 0 && field_pos < resolver_pos, "input directives must run before field directive and resolver: {log1:?}");

    // 2. Explicit null is distinguished from Undefined
    let ctx2 = AppContext::new();
    let req2 = necrassrs::Request::new(r#"{ submit(title: "x", note: null, items: []) }"#);
    let res2 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req2, &dispatcher, &ctx2)));
    let j2 = serde_json::to_value(&res2).unwrap();
    assert_eq!(j2["data"]["submit"], "x|<null>|");

    // 3. Validation error in list item skips field directive & resolver and reports inputPath
    let ctx3 = AppContext::new();
    let req3 = necrassrs::Request::new(r#"{ submit(title: "x", items: [{ name: "ok" }, { name: "  toolong  " }]) }"#);
    let res3 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req3, &dispatcher, &ctx3)));
    let j3 = serde_json::to_value(&res3).unwrap();
    assert_eq!(j3["errors"][0]["message"], "too long: max 5");
    assert_eq!(j3["errors"][0]["extensions"]["inputPath"], serde_json::json!(["items", 1, "name"]));
    let log3 = ctx3.log.lock().unwrap().clone();
    assert!(!log3.iter().any(|e| e == "field:submit" || e == "resolver:submit"), "rejected input must skip field directive and resolver");

    // 4. Validation error in recursive child reports nested inputPath
    let ctx4 = AppContext::new();
    let req4 = necrassrs::Request::new(r#"{ submit(title: "x", items: [{ name: "ok", child: { name: "toolong" } }]) }"#);
    let res4 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req4, &dispatcher, &ctx4)));
    let j4 = serde_json::to_value(&res4).unwrap();
    assert_eq!(j4["errors"][0]["extensions"]["inputPath"], serde_json::json!(["items", 0, "child", "name"]));

    println!("INPUT_E2E_OK");
}
"##,
    )
    .unwrap();

    assert_eq!(run_consumer_binary(&consumer).trim(), "INPUT_E2E_OK");
}

#[test]
fn unsupported_input_directive_type_fails_compile() {
    let sdl = r#"
directive @trim on ARGUMENT_DEFINITION
type Query {
  echo(count: Int! @trim): Int!
}
"#;
    let consumer = Consumer::new(sdl);
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();
    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    fs::write(
        &directives_path,
        r#"pub struct Trim;
impl<C: Sync> necrassrs::InputDirective<crate::generated::directives::trim, String, C> for Trim {
    async fn apply<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a <crate::generated::directives::trim as necrassrs::Directive>::Args,
        value: &'a mut String,
    ) -> Result<(), necrassrs::ResolverError> {
        *value = value.trim().to_owned();
        Ok(())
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
fn main() {
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        generated::dispatch::Directives { trim: resolvers::directives::Trim },
    );
    let req = necrassrs::Request::new("{ echo(count: 1) }");
    let _ = futures::executor::block_on(necrassrs::execute(&schema, &req, &dispatcher, &()));
}
"#,
    )
    .unwrap();
    let fail_build = consumer.build();
    assert!(
        !fail_build.status.success(),
        "applying String-only InputDirective to Int! must fail compile"
    );
}

#[test]
fn object_and_interface_directives_wrap_fields_outermost_in_order() {
    let sdl = r#"
directive @trace(label: String!) repeatable on OBJECT | INTERFACE | FIELD_DEFINITION
directive @hasRole(role: String!) on OBJECT | INTERFACE | FIELD_DEFINITION

interface Node @trace(label: "iface") {
  id: ID!
}

type User implements Node @trace(label: "obj") {
  id: ID! @trace(label: "field")
  name: String!
}

type Query @trace(label: "root") {
  user: User!
}

type Subscription @hasRole(role: "ADMIN") {
  ping: String!
}
"#;
    let consumer = Consumer::new(sdl);
    fs::write(consumer.directory.join("src/main.rs"), EMPTY_MAIN).unwrap();
    consumer.bootstrap();

    let directives_path = consumer.directory.join("src/resolvers/directives.rs");
    fs::write(
        &directives_path,
        r#"use crate::AppContext;
use crate::generated::directives;

pub struct Trace;
impl<F: necrassrs::FieldMarker + 'static, O: Send>
    necrassrs::FieldDirective<directives::trace, F, AppContext, O> for Trace
{
    async fn around<'a>(
        &'a self,
        context: &'a AppContext,
        args: &'a <directives::trace as necrassrs::Directive>::Args,
        next: necrassrs::Next<'a, O>,
    ) -> Result<O, necrassrs::ResolverError> {
        context.record(format!("{}.{}:{}", F::PARENT_TYPE, F::NAME, args.label));
        next.run().await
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
        if context.role != args.role {
            return Err(necrassrs::ResolverError::new("Forbidden"));
        }
        next.run().await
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
    pub id: necrassrs::Id,
    pub name: String,
}

impl crate::generated::resolvers::QueryResolver<AppContext> for self::Query {}
impl crate::generated::resolvers::SubscriptionResolver<AppContext> for self::Subscription {}

impl necrassrs::Resolver<crate::generated::fields::Query::user, AppContext> for self::Query {
    type Output = self::User;
    async fn resolve<'a>(
        &'a self,
        _context: &'a AppContext,
        _args: crate::generated::types::Query::user::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(User {
            id: necrassrs::Id::from("u1"),
            name: "alice".into(),
        })
    }
}

impl necrassrs::Subscriber<crate::generated::fields::Subscription::ping, AppContext> for self::Subscription {
    type Output = String;
    async fn resolve<'a>(
        &'a self,
        _context: &'a AppContext,
        _args: crate::generated::types::Subscription::ping::Args,
    ) -> Result<necrassrs::SourceStream<'a, Self::Output>, necrassrs::ResolverError> {
        Ok(necrassrs::SourceStream::from_stream(futures::stream::iter(vec![
            necrassrs::SourceEvent::Value("pong".into()),
        ])))
    }
}
"#,
    )
    .unwrap();

    fs::write(
        consumer.directory.join("src/main.rs"),
        r##"mod generated {
    include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
}
mod resolvers;

use futures::StreamExt;
use std::sync::Mutex;

pub struct AppContext {
    pub role: String,
    pub log: Mutex<Vec<String>>,
}
impl AppContext {
    fn new(role: &str) -> Self { Self { role: role.to_owned(), log: Mutex::new(Vec::new()) } }
    pub fn record(&self, s: impl Into<String>) { self.log.lock().unwrap().push(s.into()); }
}
fn assert_send<T: Send>(v: T) -> T { v }

fn main() {
    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
    let dispatcher = generated::dispatch::SchemaDispatcher::new(
        resolvers::Query,
        resolvers::Subscription,
        generated::dispatch::Directives {
            hasRole: resolvers::directives::HasRole,
            trace: resolvers::directives::Trace,
        },
    );

    // 1. User.id gets iface -> obj -> field; User.name gets obj only
    let ctx1 = AppContext::new("USER");
    let req1 = necrassrs::Request::new("{ user { id } }");
    let res1 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req1, &dispatcher, &ctx1)));
    let j1 = serde_json::to_value(&res1).unwrap();
    assert_eq!(j1["data"]["user"]["id"], "u1");
    assert_eq!(*ctx1.log.lock().unwrap(), vec![
        "Query.user:root",
        "User.id:iface",
        "User.id:obj",
        "User.id:field",
    ]);

    let ctx2 = AppContext::new("USER");
    let req2 = necrassrs::Request::new("{ user { name } }");
    let res2 = futures::executor::block_on(assert_send(necrassrs::execute(&schema, &req2, &dispatcher, &ctx2)));
    let j2 = serde_json::to_value(&res2).unwrap();
    assert_eq!(j2["data"]["user"]["name"], "alice");
    assert_eq!(*ctx2.log.lock().unwrap(), vec![
        "Query.user:root",
        "User.name:obj",
    ]);

    // 2. Subscription type-level @hasRole protects Subscription.ping
    let sub_req = necrassrs::Request::new("subscription { ping }");
    let ctx_deny = AppContext::new("USER");
    let sub_err = futures::executor::block_on(assert_send(necrassrs::subscribe(&schema, &sub_req, &dispatcher, &ctx_deny))).err().unwrap();
    assert_eq!(serde_json::to_value(&sub_err).unwrap()["errors"][0]["message"], "Forbidden");

    let ctx_ok = AppContext::new("ADMIN");
    let mut stream = futures::executor::block_on(assert_send(necrassrs::subscribe(&schema, &sub_req, &dispatcher, &ctx_ok))).ok().unwrap();
    let ev = futures::executor::block_on(stream.next()).unwrap().unwrap();
    assert_eq!(serde_json::to_value(&ev).unwrap()["data"]["ping"], "pong");

    println!("PHASE3_OK");
}
"##,
    )
    .unwrap();

    assert_eq!(run_consumer_binary(&consumer).trim(), "PHASE3_OK");
}
