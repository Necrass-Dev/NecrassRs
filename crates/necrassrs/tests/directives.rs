use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use necrassrs::{
    Directive, FieldDirective, FieldMarker, GraphQLInput, InputDirective, Next, ResolverError,
    SourceEvent, SourceStream,
};

#[allow(non_camel_case_types)]
struct trace;
struct TraceArgs {
    label: String,
}
impl Directive for trace {
    const NAME: &'static str = "trace";
    type Args = TraceArgs;
}

#[allow(non_camel_case_types)]
struct guard;
struct GuardArgs {
    allow: bool,
}
impl Directive for guard {
    const NAME: &'static str = "guard";
    type Args = GuardArgs;
}

#[allow(non_camel_case_types)]
struct upper;
struct UpperArgs;
impl Directive for upper {
    const NAME: &'static str = "upper";
    type Args = UpperArgs;
}

struct SampleField;
impl FieldMarker for SampleField {
    const PARENT_TYPE: &'static str = "Query";
    const NAME: &'static str = "sample";
}

struct Ctx {
    log: Mutex<Vec<String>>,
}
impl Ctx {
    fn new() -> Self {
        Self {
            log: Mutex::new(Vec::new()),
        }
    }
    fn push(&self, entry: impl Into<String>) {
        self.log.lock().unwrap().push(entry.into());
    }
}

struct TraceDir;
impl<F: FieldMarker + 'static, O: Send> FieldDirective<trace, F, Ctx, O> for TraceDir {
    async fn around<'a>(
        &'a self,
        context: &'a Ctx,
        args: &'a TraceArgs,
        next: Next<'a, O>,
    ) -> Result<O, ResolverError> {
        context.push(format!("{}:before", args.label));
        let out = next.run().await;
        context.push(format!("{}:after", args.label));
        out
    }
}

struct GuardDir;
impl<F: FieldMarker + 'static, O: Send> FieldDirective<guard, F, Ctx, O> for GuardDir {
    async fn around<'a>(
        &'a self,
        context: &'a Ctx,
        args: &'a GuardArgs,
        next: Next<'a, O>,
    ) -> Result<O, ResolverError> {
        context.push(format!("guard:{}.{}", F::PARENT_TYPE, F::NAME));
        if !args.allow {
            return Err(ResolverError::new("denied").with_extension("code", "FORBIDDEN"));
        }
        next.run().await
    }
}

struct UpperDir;
impl<F: FieldMarker + 'static> FieldDirective<upper, F, Ctx, String> for UpperDir {
    async fn around<'a>(
        &'a self,
        _context: &'a Ctx,
        _args: &'a UpperArgs,
        next: Next<'a, String>,
    ) -> Result<String, ResolverError> {
        Ok(next.run().await?.to_uppercase())
    }
}

fn assert_send<T: Send>(value: T) -> T {
    value
}

#[tokio::test]
async fn next_dropped_without_running_does_not_invoke_inner() {
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);
    let next: Next<'_, i32> = Next::new(move || async move {
        flag.store(true, Ordering::SeqCst);
        Ok(42)
    });
    drop(next);
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn field_directives_chain_in_order_and_transform_typed_output() {
    let ctx = Ctx::new();
    let trace_dir = TraceDir;
    let upper_dir = UpperDir;
    let t_args = TraceArgs {
        label: "outer".into(),
    };
    let u_args = UpperArgs;

    let inner = Next::new(|| async {
        ctx.push("resolver");
        Ok("hello".to_owned())
    });
    let mid = Next::new(|| async {
        <UpperDir as FieldDirective<upper, SampleField, Ctx, String>>::around(
            &upper_dir, &ctx, &u_args, inner,
        )
        .await
    });
    let out = assert_send(<TraceDir as FieldDirective<
        trace,
        SampleField,
        Ctx,
        String,
    >>::around(&trace_dir, &ctx, &t_args, mid))
    .await
    .unwrap();

    assert_eq!(out, "HELLO");
    assert_eq!(
        *ctx.log.lock().unwrap(),
        vec!["outer:before", "resolver", "outer:after"]
    );
}

#[tokio::test]
async fn field_directive_short_circuit_skips_resolver_and_preserves_extensions() {
    let ctx = Ctx::new();
    let guard_dir = GuardDir;
    let g_args = GuardArgs { allow: false };
    let called = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&called);

    let next = Next::new(move || async move {
        flag.store(true, Ordering::SeqCst);
        Ok(1)
    });
    let err = assert_send(
        <GuardDir as FieldDirective<guard, SampleField, Ctx, i32>>::around(
            &guard_dir, &ctx, &g_args, next,
        ),
    )
    .await
    .unwrap_err();

    assert!(!called.load(Ordering::SeqCst));
    assert_eq!(err.message(), "denied");
    assert_eq!(
        err.extensions()
            .unwrap()
            .get("code")
            .and_then(|v| v.as_str()),
        Some("FORBIDDEN")
    );
}

#[tokio::test]
async fn field_directive_works_with_borrowed_source_stream_and_hrtb() {
    async fn call_with_hrtb<'stream, D>(
        dir: &'stream D,
        ctx: &'stream Ctx,
        args: &'stream TraceArgs,
    ) -> Result<SourceStream<'stream, String>, ResolverError>
    where
        D: for<'s> FieldDirective<trace, SampleField, Ctx, SourceStream<'s, String>>,
    {
        let next = Next::new(move || async move {
            ctx.push("source");
            Ok(SourceStream::from_stream(futures_util::stream::iter(vec![
                SourceEvent::Value("evt".to_owned()),
            ])))
        });
        dir.around(ctx, args, next).await
    }

    let ctx = Ctx::new();
    let dir = TraceDir;
    let args = TraceArgs {
        label: "sub".into(),
    };
    let mut stream = assert_send(call_with_hrtb(&dir, &ctx, &args))
        .await
        .unwrap();
    match stream.next().await {
        Some(SourceEvent::Value(v)) => assert_eq!(v, "evt"),
        _ => panic!("expected SourceEvent::Value"),
    }
    assert_eq!(
        *ctx.log.lock().unwrap(),
        vec!["sub:before", "source", "sub:after"]
    );
}

#[allow(non_camel_case_types)]
struct trim;
struct TrimArgs;
impl Directive for trim {
    const NAME: &'static str = "trim";
    type Args = TrimArgs;
}

struct TrimDir;
impl<C: Sync> InputDirective<trim, String, C> for TrimDir {
    async fn apply<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a TrimArgs,
        value: &'a mut String,
    ) -> Result<(), ResolverError> {
        *value = value.trim().to_owned();
        Ok(())
    }
}

impl<C: Sync> InputDirective<trim, GraphQLInput<String>, C> for TrimDir {
    async fn apply<'a>(
        &'a self,
        _context: &'a C,
        _args: &'a TrimArgs,
        value: &'a mut GraphQLInput<String>,
    ) -> Result<(), ResolverError> {
        match value {
            GraphQLInput::Undefined => *value = GraphQLInput::Value("defaulted".to_owned()),
            GraphQLInput::Null => return Err(ResolverError::new("null not allowed")),
            GraphQLInput::Value(text) => *text = text.trim().to_owned(),
        }
        Ok(())
    }
}

#[tokio::test]
async fn input_directive_mutates_and_distinguishes_graphql_input_states() {
    let ctx = Ctx::new();
    let dir = TrimDir;
    let args = TrimArgs;

    let mut plain = "  hello  ".to_owned();
    assert_send(dir.apply(&ctx, &args, &mut plain))
        .await
        .unwrap();
    assert_eq!(plain, "hello");

    let mut undef = GraphQLInput::<String>::Undefined;
    assert_send(dir.apply(&ctx, &args, &mut undef))
        .await
        .unwrap();
    assert!(matches!(undef, GraphQLInput::Value(ref s) if s == "defaulted"));

    let mut null = GraphQLInput::<String>::Null;
    let err = assert_send(dir.apply(&ctx, &args, &mut null))
        .await
        .unwrap_err();
    assert_eq!(err.message(), "null not allowed");

    let mut supplied = GraphQLInput::Value("  world  ".to_owned());
    assert_send(dir.apply(&ctx, &args, &mut supplied))
        .await
        .unwrap();
    assert!(matches!(supplied, GraphQLInput::Value(ref s) if s == "world"));
}
