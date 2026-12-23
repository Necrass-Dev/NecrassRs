use crate::{
    Request, ResolvedObject, ResolvedValue, ResolverError, Response, ResponseStream, ScalarError,
    ScalarLiteralMap, SourceEvent, SourceStream, SubscriptionError,
    input::literal_to_json as input_literal_to_json,
    request::{
        PreparedRequest, RequestError, coerce_request_variables, parse_request, validate_request,
    },
    telemetry::{self, OperationSpan, Span},
};
use futures_util::{
    StreamExt,
    future::{AbortHandle, Abortable, join_all},
    stream,
};
use reed_compiler::{
    Name, Node, Schema,
    ast::{Type, Value},
    collections::{HashSet, IndexMap},
    executable::{Field, Selection},
    introspection,
    parser::SourceSpan,
    request::input_work,
    response::{GraphQLError, JsonMap, JsonValue, ResponseDataPathSegment},
    schema::{ExtendedType, FieldDefinition, ObjectType},
    validation::{Valid, ValidationOptions},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::AtomicU8,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Original SDL coordinates of a field to resolve, independent of query aliases.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FieldCoordinate<'a> {
    /// Name of the object type declaring the field.
    pub parent_type: &'a str,
    /// Field name as written in SDL, not its response alias or Rust identifier.
    pub field: &'a str,
}

/// Connects execution to application resolvers for Context type `C`.
///
/// Usually implemented by the generated `SchemaDispatcher`. Applications can
/// provide a custom dispatcher when integrating directly with the runtime.
pub trait Dispatcher<C> {
    /// Validates one custom scalar value during variable coercion.
    ///
    /// Generated dispatchers call [`crate::Scalar::parse_value`]. The default
    /// accepts the value so existing handwritten dispatchers remain compatible.
    fn validate_custom_scalar_variable(
        &self,
        _scalar_name: &str,
        _value: &JsonValue,
    ) -> Result<(), ScalarError> {
        Ok(())
    }

    /// Validates one custom scalar literal applied through a default value.
    fn validate_custom_scalar_literal(
        &self,
        _scalar_name: &str,
        _value: &Value,
    ) -> Result<(), ScalarError> {
        Ok(())
    }

    /// Resolves a selected field using coerced arguments and request Context.
    ///
    /// Argument keys are original SDL names. The returned `Send` future may
    /// borrow these inputs for the call lifetime. Return [`ResolverError`] for
    /// application failures; execution adds the response path and location and
    /// completes the returned value tree according to the field's declared type.
    /// Embedded conversion errors receive their list-index response paths during
    /// completion; they do not discard successful sibling items.
    fn resolve<'a>(
        &'a self,
        context: &'a C,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
    ) -> impl Future<Output = Result<ResolvedValue<C>, ResolverError>> + Send + 'a;

    /// Resolves a field while retaining the original kinds of literal arguments.
    fn resolve_with_literals<'a>(
        &'a self,
        context: &'a C,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
        _argument_literals: &'a ScalarLiteralMap,
    ) -> impl Future<Output = Result<ResolvedValue<C>, ResolverError>> + Send + 'a {
        self.resolve(context, coordinate, arguments)
    }

    /// Resolves a field while retaining literal arguments and the immediate child selection.
    fn resolve_with_selection<'a>(
        &'a self,
        context: &'a C,
        coordinate: FieldCoordinate<'a>,
        arguments: &'a JsonMap,
        argument_literals: &'a ScalarLiteralMap,
        _selection: &'a crate::Selection,
    ) -> impl Future<Output = Result<ResolvedValue<C>, ResolverError>> + Send + 'a {
        self.resolve_with_literals(context, coordinate, arguments, argument_literals)
    }

    /// Creates the source stream for a selected subscription root field.
    fn resolve_event_stream<'stream, 'call>(
        &'stream self,
        _context: &'stream C,
        _coordinate: FieldCoordinate<'call>,
        _arguments: &'call JsonMap,
        _argument_literals: &'call ScalarLiteralMap,
    ) -> impl Future<Output = Result<SourceStream<'stream, ResolvedValue<C>>, ResolverError>>
    + Send
    + 'call
    where
        'stream: 'call,
    {
        async {
            Err(ResolverError::new(
                "Subscription sources are not supported.",
            ))
        }
    }

    /// Creates the source stream while retaining the immediate child selection.
    fn resolve_event_stream_with_selection<'stream, 'call>(
        &'stream self,
        context: &'stream C,
        coordinate: FieldCoordinate<'call>,
        arguments: &'call JsonMap,
        argument_literals: &'call ScalarLiteralMap,
        _selection: &'call crate::Selection,
    ) -> impl Future<Output = Result<SourceStream<'stream, ResolvedValue<C>>, ResolverError>>
    + Send
    + 'call
    where
        'stream: 'call,
    {
        self.resolve_event_stream(context, coordinate, arguments, argument_literals)
    }
}

/// Server-controlled execution settings.
///
/// [`Default`] enables introspection, disables scalar tracing, sets the
/// validation-work multiplier to 8, the token limit to 15,000, the request
/// error limit to 100, the argument work limit to 64 MiB, the field and list
/// item limits to 50,000 each, the introspection node limit to 100,000, and the
/// variable depth limit to 128. The multiplier is applied to the number of
/// selection, directive, argument, and nested-value nodes physically present in
/// the document; the minimum allowed work is 2,048. Request input cannot change
/// these settings.
///
/// The struct is non-exhaustive, so build it from [`Default`] and the setters,
/// which keeps the code compiling when later releases add options:
///
/// ```
/// use necrassrs::ExecutionOptions;
///
/// let options = ExecutionOptions::default()
///     .introspection(false)
///     .token_limit(10_000);
/// assert!(!options.introspection);
/// ```
///
/// A struct expression does not compile outside this crate, even with
/// `..Default::default()`:
///
/// ```compile_fail,E0639
/// let options = necrassrs::ExecutionOptions {
///     introspection: false,
///     ..Default::default()
/// };
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ExecutionOptions {
    /// Whether `__schema` and `__type` may be queried. Enabled by default.
    pub introspection: bool,
    /// Whether scalar and enum fields receive tracing spans. Disabled by default.
    pub trace_scalars: bool,
    /// Allowed repeated validation work relative to physical document work.
    ///
    /// Defaults to 8. Zero applies only the fixed 2,048-work minimum. Larger
    /// values permit more repeated work from shared fragments, and from
    /// merging fields that share a response name, before rejection. Merging
    /// counts the selections it visits, including a shared fragment expanded
    /// again under each parent that selects its own fields next to the
    /// spread, a copy of each field selected on an interface or union for
    /// every object type that selects the same response name, and the
    /// argument values it compares.
    /// This is controlled by the application, not by GraphQL request input.
    pub validation_work_multiplier: usize,
    /// Maximum number of lexical tokens parsed from a request document.
    ///
    /// Defaults to 15,000, matching Apollo Router's `parser_max_tokens`.
    /// Whitespace, commas, comments, and lexical errors count as tokens.
    /// Longer documents are rejected as syntax errors.
    pub token_limit: usize,
    /// Maximum number of errors returned for a document that fails parsing or
    /// validation.
    ///
    /// Defaults to 100. A document with more syntax or validation errors is
    /// still rejected, but only this many errors are collected and returned:
    /// errors past the limit are discarded as they are found, and the last
    /// returned error says that further errors were omitted. An error for an
    /// exceeded token, recursion, or validation-work limit is kept in place
    /// of other errors. Zero behaves like one. This is controlled by the
    /// application, not by GraphQL request input.
    pub request_error_limit: usize,
    /// Maximum nesting of the introspection list fields `fields`, `inputFields`,
    /// `interfaces`, and `possibleTypes`.
    ///
    /// Defaults to 2, matching graphql-js. Nesting is counted through inline
    /// fragments and fragment spreads. Operations that select `__schema` or
    /// `__type` with deeper nesting are rejected as request errors before
    /// introspection runs. Zero rejects any selection of those fields. This is
    /// controlled by the application, not by GraphQL request input.
    pub introspection_list_depth_limit: usize,
    /// Maximum argument work passed to resolvers for one response.
    ///
    /// Defaults to 67,108,864 (64 MiB). Work approximates the bytes that coerced
    /// argument values occupy while they are built and passed: every null,
    /// scalar, or enum value costs 256, every list or input object costs 320,
    /// every input object field adds 32, and every string adds its length in
    /// bytes. Input object fields filled in from default values count like
    /// provided ones. Every resolver call adds the work of its coerced
    /// arguments. A call is charged again when aliases or list items repeat
    /// it, because each call receives its own arguments. A field whose
    /// arguments would exceed the limit is not resolved and produces a field
    /// error; for a subscription root field, the subscription fails with a
    /// request error instead. Coercion stops as soon as the limit would be
    /// exceeded. Work done coercing arguments that then fail, whether by
    /// exceeding the limit or for another reason, stays charged, so repeating
    /// such a field under aliases cannot repeat the work without bound. The
    /// coerced variable values of a request are limited to
    /// the same amount, and exceeding it is a request error. Each subscription
    /// event starts with a new budget. Zero allows only fields without
    /// argument values. This is controlled by the application, not by GraphQL
    /// request input.
    pub argument_work_limit: usize,
    /// Maximum number of fields executed for one response.
    ///
    /// Defaults to 50,000. Every field in a selection set counts once per
    /// parent object, including `__typename` and fields repeated through
    /// aliases, fragments, or list items. Introspection fields count toward
    /// [`introspection_node_limit`](Self::introspection_node_limit) instead.
    /// Fields are charged before they start. When the limit is exceeded,
    /// execution stops starting fields, drops resolver futures that are still
    /// pending, and the response has `data: null` and one error. Each
    /// subscription event starts with a new budget. This is
    /// controlled by the application, not by GraphQL request input.
    pub field_limit: usize,
    /// Maximum number of list items completed for one response.
    ///
    /// Defaults to 50,000. Every item of every list value returned by a
    /// resolver counts once, including items of nested lists and lists
    /// repeated through aliases. Items are charged before they are completed.
    /// When the limit is exceeded, the response has `data: null` and one
    /// error. Each subscription event starts with a new budget. This is
    /// controlled by the application, not by GraphQL request input.
    pub list_item_limit: usize,
    /// Maximum number of values generated by schema introspection.
    ///
    /// Defaults to 100,000. Every introspection field value and list item
    /// counts once, including `__typename` and values repeated under
    /// different aliases. The standard full introspection query needs about
    /// 280 values per object type with 10 fields of 2 arguments each, so the
    /// default admits schemas of roughly 350 such types.
    /// Generation stops as soon as the limit is exceeded and the request fails
    /// with a request error. This is controlled by the application, not by
    /// GraphQL request input.
    pub introspection_node_limit: usize,
    /// Maximum nesting depth of each coerced variable and argument value.
    ///
    /// Defaults to 128, matching the default recursion limit of `serde_json`,
    /// so the maintained adapters never parse a provided variable deeper than
    /// the default. A shallow variable can still exceed it once input object
    /// defaults are filled in. Each array or object in a value counts one level,
    /// including those inside custom scalar values and those filled in from
    /// input object default values; scalars and null count none. A deeper
    /// variable value is rejected as a request error before any resolver runs.
    /// A deeper argument value, including a variable nested inside an argument
    /// literal, produces a field error, or a request error for a subscription
    /// root field. Coercion stops as soon as a value would nest deeper. Zero
    /// admits only scalar and null values. Raising the limit lets applications
    /// that build variables in memory pass deeper values, which costs call
    /// stack during coercion and argument conversion. This is controlled by the
    /// application, not by GraphQL request input.
    pub variable_depth_limit: usize,
}

impl Default for ExecutionOptions {
    fn default() -> Self {
        Self {
            introspection: true,
            trace_scalars: false,
            validation_work_multiplier: reed_compiler::validation::ValidationOptions::default()
                .work_multiplier,
            token_limit: 15_000,
            request_error_limit: reed_compiler::validation::DEFAULT_DIAGNOSTIC_LIMIT,
            introspection_list_depth_limit: reed_compiler::introspection::DEFAULT_MAX_LIST_DEPTH,
            argument_work_limit: DEFAULT_ARGUMENT_WORK_LIMIT,
            field_limit: DEFAULT_FIELD_LIMIT,
            list_item_limit: DEFAULT_LIST_ITEM_LIMIT,
            introspection_node_limit: reed_compiler::resolvers::DEFAULT_RESPONSE_NODE_LIMIT,
            variable_depth_limit: reed_compiler::request::DEFAULT_VARIABLE_DEPTH_LIMIT,
        }
    }
}

impl ExecutionOptions {
    /// Sets [`introspection`](Self::introspection).
    pub fn introspection(mut self, introspection: bool) -> Self {
        self.introspection = introspection;
        self
    }

    /// Sets [`trace_scalars`](Self::trace_scalars).
    pub fn trace_scalars(mut self, trace_scalars: bool) -> Self {
        self.trace_scalars = trace_scalars;
        self
    }

    /// Sets [`validation_work_multiplier`](Self::validation_work_multiplier).
    pub fn validation_work_multiplier(mut self, validation_work_multiplier: usize) -> Self {
        self.validation_work_multiplier = validation_work_multiplier;
        self
    }

    /// Sets [`token_limit`](Self::token_limit).
    pub fn token_limit(mut self, token_limit: usize) -> Self {
        self.token_limit = token_limit;
        self
    }

    /// Sets [`request_error_limit`](Self::request_error_limit).
    pub fn request_error_limit(mut self, request_error_limit: usize) -> Self {
        self.request_error_limit = request_error_limit;
        self
    }

    /// Sets [`introspection_list_depth_limit`](Self::introspection_list_depth_limit).
    pub fn introspection_list_depth_limit(mut self, introspection_list_depth_limit: usize) -> Self {
        self.introspection_list_depth_limit = introspection_list_depth_limit;
        self
    }

    /// Sets [`argument_work_limit`](Self::argument_work_limit).
    pub fn argument_work_limit(mut self, argument_work_limit: usize) -> Self {
        self.argument_work_limit = argument_work_limit;
        self
    }

    /// Sets [`field_limit`](Self::field_limit).
    pub fn field_limit(mut self, field_limit: usize) -> Self {
        self.field_limit = field_limit;
        self
    }

    /// Sets [`list_item_limit`](Self::list_item_limit).
    pub fn list_item_limit(mut self, list_item_limit: usize) -> Self {
        self.list_item_limit = list_item_limit;
        self
    }

    /// Sets [`introspection_node_limit`](Self::introspection_node_limit).
    pub fn introspection_node_limit(mut self, introspection_node_limit: usize) -> Self {
        self.introspection_node_limit = introspection_node_limit;
        self
    }

    /// Sets [`variable_depth_limit`](Self::variable_depth_limit).
    pub fn variable_depth_limit(mut self, variable_depth_limit: usize) -> Self {
        self.variable_depth_limit = variable_depth_limit;
        self
    }
}

const DEFAULT_ARGUMENT_WORK_LIMIT: usize = 64 << 20;
const DEFAULT_FIELD_LIMIT: usize = 50_000;
const DEFAULT_LIST_ITEM_LIMIT: usize = 50_000;

const BUDGET_WITHIN: u8 = 0;
const BUDGET_FIELDS: u8 = 1;
const BUDGET_LIST_ITEMS: u8 = 2;

/// Request-scoped counts of executed fields and completed list items.
///
/// Work is charged before the futures that perform it are created. The first
/// charge that exceeds a limit records which limit was exceeded; later charges
/// fail, so concurrent branches stop starting new work and the response is
/// replaced by a single error.
#[derive(Debug)]
pub(crate) struct ExecutionBudget {
    field_limit: usize,
    list_item_limit: usize,
    fields: AtomicUsize,
    list_items: AtomicUsize,
    exceeded: AtomicU8,
    /// Aborts the execution future in progress once a limit is exceeded.
    abort: Mutex<Option<AbortHandle>>,
}

impl Default for ExecutionBudget {
    fn default() -> Self {
        Self::new(ExecutionOptions::default())
    }
}

impl ExecutionBudget {
    pub(crate) fn new(options: ExecutionOptions) -> Self {
        Self {
            field_limit: options.field_limit,
            list_item_limit: options.list_item_limit,
            fields: AtomicUsize::new(0),
            list_items: AtomicUsize::new(0),
            exceeded: AtomicU8::new(BUDGET_WITHIN),
            abort: Mutex::default(),
        }
    }

    fn reset_usage(&self) {
        self.fields.store(0, Ordering::Relaxed);
        self.list_items.store(0, Ordering::Relaxed);
        self.exceeded.store(BUDGET_WITHIN, Ordering::Relaxed);
    }

    /// Runs `future` until it completes or a limit is exceeded.
    ///
    /// Exceeding a limit drops `future`, including resolvers that already
    /// started and are still pending, so the error response does not wait for
    /// them. Returns `None` when the limit was exceeded.
    async fn run<F: Future>(&self, future: F) -> Option<F::Output> {
        let (handle, registration) = AbortHandle::new_pair();
        *self.abort.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
        if self.is_exceeded() {
            return None;
        }
        let output = Abortable::new(future, registration).await.ok();
        output.filter(|_| !self.is_exceeded())
    }

    /// Whether a limit has been exceeded, so no further work may start.
    fn is_exceeded(&self) -> bool {
        self.exceeded.load(Ordering::Relaxed) != BUDGET_WITHIN
    }

    fn charge_fields(&self, count: usize) -> bool {
        self.charge(&self.fields, self.field_limit, count, BUDGET_FIELDS)
    }

    fn charge_list_items(&self, count: usize) -> bool {
        self.charge(
            &self.list_items,
            self.list_item_limit,
            count,
            BUDGET_LIST_ITEMS,
        )
    }

    fn charge(&self, used: &AtomicUsize, limit: usize, count: usize, kind: u8) -> bool {
        if self.is_exceeded() {
            return false;
        }
        let mut current = used.load(Ordering::Relaxed);
        loop {
            let Some(total) = current.checked_add(count).filter(|total| *total <= limit) else {
                if self
                    .exceeded
                    .compare_exchange(BUDGET_WITHIN, kind, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                    && let Some(abort) = self
                        .abort
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                {
                    abort.abort();
                }
                return false;
            };
            match used.compare_exchange_weak(current, total, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// The error replacing the response once a limit has been exceeded.
    fn exceeded_error(&self, prepared: &PreparedRequest) -> Option<GraphQLError> {
        let message = match self.exceeded.load(Ordering::Relaxed) {
            BUDGET_FIELDS => format!(
                "Field limit exceeded: this response would execute more than {} fields.",
                self.field_limit
            ),
            BUDGET_LIST_ITEMS => format!(
                "List item limit exceeded: this response would complete more than {} list items.",
                self.list_item_limit
            ),
            _ => return None,
        };
        Some(GraphQLError::new(message, None, &prepared.document.sources))
    }
}

/// Validates and executes a request with introspection enabled.
///
/// Equivalent to [`execute_with_options`] with [`ExecutionOptions::default`].
/// The application owns the validated schema, dispatcher, and Context; the
/// returned future borrows them and is `Send`. Validation failures are returned
/// as request-error [`Response`] values.
///
/// # Scheduling and cancellation
///
/// Query-root fields, fields in nested selection sets, and list items are polled
/// concurrently. Top-level mutation fields are awaited serially in document order;
/// nested selections below each mutation field use normal concurrent execution.
/// A mutation field that propagates null to the operation root prevents later
/// top-level mutation fields from starting.
///
/// Concurrent scheduling does not change response ordering. Object fields retain
/// query order, list items retain input order, and execution errors are merged in
/// the corresponding field or item order. Applications must not rely on sibling
/// resolver start or completion order.
///
/// Execution does not spawn independent field tasks. Concurrency is bounded
/// only indirectly: [`ExecutionOptions::field_limit`] and
/// [`ExecutionOptions::list_item_limit`] bound the fields and list items that
/// may start in one response. Exceeding either limit drops the in-progress
/// field futures, as does dropping the returned future; neither rolls back
/// external effects that resolvers have already performed.
///
/// # Example
///
/// ```
/// use necrassrs::{Dispatcher, FieldCoordinate, JsonMap, ResolvedValue, Request,
///     ResolverError, Schema, execute};
///
/// struct Greeting;
/// impl Dispatcher<()> for Greeting {
///     async fn resolve<'a>(
///         &'a self, _context: &'a (), coordinate: FieldCoordinate<'a>,
///         _arguments: &'a JsonMap,
///     ) -> Result<ResolvedValue<()>, ResolverError> {
///         match (coordinate.parent_type, coordinate.field) {
///             ("Query", "hello") => Ok(ResolvedValue::Json("Hello, Sheri".into())),
///             _ => Err(ResolverError::new("Unknown field")),
///         }
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let schema = Schema::parse_and_validate(
///     "type Query { hello: String! }", "schema.graphql",
/// ).unwrap();
/// let response = execute(&schema, &Request::new("{ hello }"), &Greeting, &()).await;
/// assert!(!response.is_request_error());
/// # }
/// ```
pub async fn execute<C, D>(
    schema: &Valid<Schema>,
    request: &Request,
    dispatcher: &D,
    context: &C,
) -> Response
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    execute_with_options(
        schema,
        request,
        dispatcher,
        context,
        ExecutionOptions::default(),
    )
    .await
}

fn request_phase<T>(
    span: &Span,
    f: impl FnOnce() -> Result<T, RequestError>,
) -> Result<T, RequestError> {
    span.in_scope(|| {
        let result = f();
        if result.is_err() {
            telemetry::record_request_error();
        }
        result
    })
}

fn prepare_instrumented<C, D>(
    schema: &Valid<Schema>,
    request: &Request,
    dispatcher: &D,
    operation_span: &Span,
    options: ExecutionOptions,
) -> Result<PreparedRequest, RequestError>
where
    D: Dispatcher<C>,
{
    let parse = operation_span.in_scope(|| Span::phase("necrassrs.parse"));
    let ast = operation_span.in_scope(|| {
        request_phase(&parse, || {
            parse_request(request, options.token_limit, options.request_error_limit)
        })
    })?;

    let validate = operation_span.in_scope(|| Span::phase("necrassrs.validate"));
    let operation = operation_span.in_scope(|| {
        request_phase(&validate, || {
            validate_request(
                schema,
                request,
                ast,
                ValidationOptions::default()
                    .work_multiplier(options.validation_work_multiplier)
                    .diagnostic_limit(options.request_error_limit),
            )
        })
    })?;
    operation_span.identify_operation(
        operation.operation.operation_type.name(),
        operation.operation.name.as_deref(),
    );
    operation_span.in_scope(|| {
        request_phase(&validate, || {
            crate::request::check_mutations_allowed(request, &operation)
        })
    })?;

    let coerce = operation_span.in_scope(|| Span::phase("necrassrs.coerce_variables"));
    operation_span.in_scope(|| {
        request_phase(&coerce, || {
            let mut prepared = coerce_request_variables(schema, request, operation, &options)?;
            validate_custom_scalar_variables::<C, D>(schema, &mut prepared, dispatcher)
                .map_err(|error| RequestError::from(vec![*error]))?;
            prepared.execution_budget = ExecutionBudget::new(options);
            Ok(prepared)
        })
    })
}

/// Validates a subscription request and creates its source stream.
pub fn subscribe<'a, C, D>(
    schema: &'a Valid<Schema>,
    request: &Request,
    dispatcher: &'a D,
    context: &'a C,
) -> impl Future<Output = Result<ResponseStream<'a>, Response>> + Send + 'a
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    subscribe_with_options(
        schema,
        request,
        dispatcher,
        context,
        ExecutionOptions::default(),
    )
}

/// Validates a subscription request and creates its source stream with server settings.
pub fn subscribe_with_options<'a, C, D>(
    schema: &'a Valid<Schema>,
    request: &Request,
    dispatcher: &'a D,
    context: &'a C,
    options: ExecutionOptions,
) -> impl Future<Output = Result<ResponseStream<'a>, Response>> + Send + 'a
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    let parent_span = Span::current();
    let operation_span = OperationSpan::new();
    let prepared =
        prepare_instrumented::<C, D>(schema, request, dispatcher, operation_span.span(), options);
    let span = operation_span.span().clone();
    async move {
        span.run(async move {
            let mut operation_span = operation_span;
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    let response = Response::from(error);
                    operation_span.finish_response(&response);
                    return Err(response);
                }
            };
            if !prepared.operation.is_subscription() {
                telemetry::record_request_error();
                let response = Response::request_error(GraphQLError::new(
                    "Expected a subscription operation.",
                    prepared.operation.location(),
                    &prepared.document.sources,
                ));
                operation_span.finish_response(&response);
                return Err(response);
            }

            let fields = collect_fields(schema, &prepared);
            let Some((response_key, selected_fields)) = fields.first() else {
                telemetry::record_request_error();
                let response = Response::request_error(GraphQLError::new(
                    "Subscription must select one root field.",
                    prepared.operation.location(),
                    &prepared.document.sources,
                ));
                operation_span.finish_response(&response);
                return Err(response);
            };
            let field = selected_fields[0];
            let object_type = schema
                .get_object(prepared.operation.selection_set.ty.as_str())
                .expect("validated subscription root must be an object");
            let definition = schema
                .type_field(object_type.name.as_str(), field.name.as_str())
                .expect("validated subscription selection must have a field definition");
            let path = vec![ResponseDataPathSegment::Field(response_key.clone())];
            let arguments = match field_arguments(schema, &prepared, &path, field, definition) {
                Ok(arguments) => arguments,
                Err(error) => {
                    telemetry::record_request_error();
                    let response = Response::request_error(*error);
                    operation_span.finish_response(&response);
                    return Err(response);
                }
            };
            let source = match dispatcher
                .resolve_event_stream_with_selection(
                    context,
                    FieldCoordinate {
                        parent_type: object_type.name.as_str(),
                        field: field.name.as_str(),
                    },
                    &arguments.values,
                    &arguments.literals,
                    &child_selection(schema, &prepared, selected_fields, definition),
                )
                .await
            {
                Ok(source) => source,
                Err(error) => {
                    telemetry::record_request_error();
                    let response = source_creation_error(&prepared, selected_fields, error);
                    operation_span.finish_response(&response);
                    return Err(response);
                }
            };

            let state = SubscriptionState {
                schema,
                prepared,
                context,
                source: Some(source),
                options,
                operation_span,
                parent_span,
            };
            Ok(ResponseStream::from_stream(stream::unfold(
                state,
                |mut state| {
                    let span = state.operation_span.span().clone();
                    let parent = state.parent_span.clone();
                    async move {
                        parent
                            .run(span.run(async move {
                                let event = match state.source.as_mut() {
                                    Some(source) => source.next().await,
                                    None => None,
                                };
                                match event {
                                    None => {
                                        state.operation_span.complete();
                                        None
                                    }
                                    Some(SourceEvent::SourceError(error)) => {
                                        state.source = None;
                                        state.operation_span.span().record_error(
                                            &[],
                                            "necrassrs.subscription_source_error",
                                        );
                                        state.operation_span.mark_source_error();
                                        state.operation_span.complete();
                                        Some((Err(SubscriptionError::Source(error)), state))
                                    }
                                    Some(event) => {
                                        let event_span =
                                            Span::subscription_event(state.operation_span.span());
                                        let response = event_span
                                            .run(execute_subscription_event(
                                                state.schema,
                                                &state.prepared,
                                                state.context,
                                                state.options,
                                                event,
                                            ))
                                            .await;
                                        if response.has_errors() {
                                            event_span.mark_error("necrassrs.execution_error");
                                            state.operation_span.mark_execution_error();
                                        }
                                        Some((Ok(response), state))
                                    }
                                }
                            }))
                            .await
                    }
                },
            )))
        })
        .await
    }
}

struct SubscriptionState<'a, C> {
    schema: &'a Valid<Schema>,
    prepared: PreparedRequest,
    context: &'a C,
    source: Option<SourceStream<'a, ResolvedValue<C>>>,
    options: ExecutionOptions,
    operation_span: OperationSpan,
    parent_span: Span,
}

fn source_creation_error(
    prepared: &PreparedRequest,
    fields: &[&Field],
    error: ResolverError,
) -> Response {
    let ResolverError {
        message,
        extensions,
    } = error;
    let mut error = GraphQLError::new(
        message,
        fields[0].name.location(),
        &prepared.document.sources,
    );
    error
        .locations
        .extend(fields[1..].iter().filter_map(|field| {
            field
                .name
                .location()?
                .line_column(&prepared.document.sources)
        }));
    error.extensions = extensions.unwrap_or_default();
    Response::request_error(error)
}

async fn execute_subscription_event<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    context: &C,
    options: ExecutionOptions,
    event: SourceEvent<ResolvedValue<C>>,
) -> Response
where
    C: Sync,
{
    prepared.argument_work.reset_usage();
    prepared.execution_budget.reset_usage();
    if !prepared.execution_budget.charge_fields(1) {
        return budget_exceeded_response(prepared);
    }
    let fields = collect_fields(schema, prepared);
    let (response_key, fields) = fields
        .into_iter()
        .next()
        .expect("validated subscription must select one root field");
    let field = fields[0];
    let object_type = schema
        .get_object(prepared.operation.selection_set.ty.as_str())
        .expect("validated subscription root must be an object");
    let definition = schema
        .type_field(object_type.name.as_str(), field.name.as_str())
        .expect("validated subscription selection must have a field definition");
    let path = vec![ResponseDataPathSegment::Field(response_key.clone())];
    let field_span = field_span(schema, object_type, field, definition, &path, options);
    telemetry::run(field_span, async move {
        let mut errors = Vec::new();
        let value = match event {
            SourceEvent::Value(value) => value,
            SourceEvent::FieldError(error) => {
                telemetry::record_error(&path, "necrassrs.resolver_error");
                errors.push(*subscription_field_error_to_graphql_error(
                    prepared, &fields, &path, error,
                ));
                if definition.ty.is_non_null() {
                    return Response::execution(None, errors);
                }
                ResolvedValue::Json(JsonValue::Null)
            }
            SourceEvent::SourceError(_) => {
                unreachable!("source errors terminate before execution")
            }
        };
        let completed = prepared
            .execution_budget
            .run(complete_value(
                schema,
                prepared,
                &fields,
                &definition.ty,
                value,
                context,
                &path,
                &mut errors,
                options,
            ))
            .await;
        let Some(completed) = completed else {
            return budget_exceeded_response(prepared);
        };
        let data = match completed {
            Ok(value) => Some(JsonMap::from_iter([(response_key.as_str().into(), value)])),
            Err(PropagateNull) => None,
        };
        Response::execution(data, errors)
    })
    .await
}

fn subscription_field_error_to_graphql_error(
    prepared: &PreparedRequest,
    fields: &[&Field],
    path: &[ResponseDataPathSegment],
    error: ResolverError,
) -> Box<GraphQLError> {
    let ResolverError {
        message,
        extensions,
    } = error;
    let location = |field: &Field| {
        field
            .alias
            .as_ref()
            .and_then(|alias| alias.location())
            .or_else(|| field.name.location())
    };
    let mut error = new_execution_error(prepared, path, message, location(fields[0]));
    error.locations.extend(
        fields[1..]
            .iter()
            .filter_map(|field| location(field)?.line_column(&prepared.document.sources)),
    );
    error.extensions = extensions.unwrap_or_default();
    error
}

/// Executes a request with server-owned settings.
///
/// Performs document validation, operation selection, and variable coercion
/// before invoking the dispatcher. Subscription operations are rejected.
/// Disabling introspection rejects selected `__schema` and `__type` fields
/// before resolver calls; `__typename` remains available.
///
/// Resolver errors become execution errors and follow GraphQL null propagation.
/// Resolver panics are not caught. Applications enforcing termination for
/// unimplemented resolvers must set `panic = "abort"` in their root Cargo profiles.
/// Scheduling and cancellation follow [`execute`]. See that function for a complete
/// example. To disable introspection, pass
/// `ExecutionOptions::default().introspection(false)` as the final argument here.
pub async fn execute_with_options<C, D>(
    schema: &Valid<Schema>,
    request: &Request,
    dispatcher: &D,
    context: &C,
    options: ExecutionOptions,
) -> Response
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    let mut operation_span = OperationSpan::new();
    let response = match prepare_instrumented::<C, D>(
        schema,
        request,
        dispatcher,
        operation_span.span(),
        options,
    ) {
        Ok(prepared) => {
            let execute_span = operation_span
                .span()
                .in_scope(|| Span::phase("necrassrs.execute"));
            operation_span
                .span()
                .run(execute_span.run(execute_prepared(
                    schema, prepared, dispatcher, context, options,
                )))
                .await
        }
        Err(error) => error.into(),
    };
    operation_span.finish_response(&response);
    response
}

async fn execute_prepared<C, D>(
    schema: &Valid<Schema>,
    prepared: PreparedRequest,
    dispatcher: &D,
    context: &C,
    options: ExecutionOptions,
) -> Response
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    if prepared.operation.is_subscription() {
        telemetry::record_request_error();
        return Response::response_stream_required(GraphQLError::new(
            "Subscription operations require a response stream.",
            prepared.operation.location(),
            &prepared.document.sources,
        ));
    }

    let object_type = schema
        .get_object(prepared.operation.selection_set.ty.as_str())
        .expect("validated operation root must be an object");

    let fields = collect_fields(schema, &prepared);
    let introspection_field = fields
        .values()
        .map(|fields| fields[0])
        .find(|field| matches!(field.name.as_str(), "__schema" | "__type"));
    if let Some(field) = introspection_field.filter(|_| !options.introspection) {
        telemetry::record_request_error();
        return Response::request_error(GraphQLError::new(
            "Schema introspection is disabled.",
            field.name.location(),
            &prepared.document.sources,
        ));
    }

    let mut introspection_data = JsonMap::new();
    let mut errors = Vec::new();
    if introspection_field.is_some() {
        if let Err(error) = introspection::check_max_depth_with_limit(
            &prepared.document,
            &prepared.operation,
            options.introspection_list_depth_limit,
        ) {
            telemetry::record_request_error();
            return Response::request_error(error.to_graphql_error(&prepared.document.sources));
        }
        match introspection::partial_execute_with_node_limit(
            schema,
            &schema.implementers_map(),
            &prepared.document,
            &prepared.operation,
            &prepared.variables,
            options.introspection_node_limit,
        ) {
            Ok(response) => {
                errors = response.errors;
                let Some(data) = response.data else {
                    // An error under a non-null introspection field reached the root,
                    // so the response data is null whatever the other fields return.
                    return Response::execution(None, errors);
                };
                introspection_data = data;
            }
            Err(error) => {
                telemetry::record_request_error();
                return Response::request_error(error.to_graphql_error(&prepared.document.sources));
            }
        }
    }

    let mut data = JsonMap::new();
    let root_field_count = fields
        .values()
        .filter(|fields| !matches!(fields[0].name.as_str(), "__schema" | "__type"))
        .count();
    if !prepared.execution_budget.charge_fields(root_field_count) {
        return budget_exceeded_response(&prepared);
    }
    if prepared.operation.is_mutation() {
        for (response_key, fields) in fields {
            let executed = prepared
                .execution_budget
                .run(execute_root_field(
                    schema,
                    &prepared,
                    object_type,
                    response_key,
                    fields,
                    &introspection_data,
                    dispatcher,
                    context,
                    options,
                ))
                .await;
            let Some((response_key, value, mut field_errors)) = executed else {
                return budget_exceeded_response(&prepared);
            };
            errors.append(&mut field_errors);

            match value {
                Some(Ok(value)) => {
                    data.insert(response_key.as_str(), value);
                }
                Some(Err(PropagateNull)) => return Response::execution(None, errors),
                None => {}
            }
        }

        return Response::execution(Some(data), errors);
    }

    let results = prepared
        .execution_budget
        .run(join_all(fields.into_iter().map(
            |(response_key, fields)| {
                execute_root_field(
                    schema,
                    &prepared,
                    object_type,
                    response_key,
                    fields,
                    &introspection_data,
                    dispatcher,
                    context,
                    options,
                )
            },
        )))
        .await;
    let Some(results) = results else {
        return budget_exceeded_response(&prepared);
    };
    let mut propagate_null = false;
    for (response_key, value, mut field_errors) in results {
        errors.append(&mut field_errors);

        match value {
            Some(Ok(value)) => {
                data.insert(response_key.as_str(), value);
            }
            Some(Err(PropagateNull)) => propagate_null = true,
            None => {}
        }
    }

    Response::execution((!propagate_null).then_some(data), errors)
}

/// Replaces the response after a field or list item limit is exceeded.
fn budget_exceeded_response(prepared: &PreparedRequest) -> Response {
    let error = prepared
        .execution_budget
        .exceeded_error(prepared)
        .expect("budget must be exceeded");
    Response::execution(None, vec![error])
}

fn validate_custom_scalar_variables<C, D>(
    schema: &Valid<Schema>,
    prepared: &mut PreparedRequest,
    dispatcher: &D,
) -> Result<(), Box<GraphQLError>>
where
    D: Dispatcher<C>,
{
    prepare_variable_literals(schema, prepared, |prepared, definition, value, literal| {
        validate_custom_scalar_value::<C, D>(
            schema,
            &definition.ty,
            value,
            Some(literal),
            dispatcher,
        )
        .map_err(
            |ResolverError {
                 message,
                 extensions,
             }| {
                let mut error =
                    GraphQLError::new(message, definition.location(), &prepared.document.sources);
                error.extensions = extensions.unwrap_or_default();
                Box::new(error)
            },
        )
    })
}

/// Computes the GraphQL literal of each coerced variable once and stores it in
/// `prepared.variable_literals`, so field argument coercion does not rebuild it per use.
///
/// `inspect` runs after each literal is computed, in variable definition order; the first
/// error from either step stops preparation.
pub(crate) fn prepare_variable_literals(
    schema: &Valid<Schema>,
    prepared: &mut PreparedRequest,
    mut inspect: impl FnMut(
        &PreparedRequest,
        &Node<reed_compiler::ast::VariableDefinition>,
        &JsonValue,
        &Node<Value>,
    ) -> Result<(), Box<GraphQLError>>,
) -> Result<(), Box<GraphQLError>> {
    let mut literals = std::collections::HashMap::with_capacity(prepared.operation.variables.len());
    let mut budget = InputBudget::new(&prepared.argument_work, prepared.argument_work.limit);
    for definition in &prepared.operation.variables {
        let Some(value) = prepared.variables.get(definition.name.as_str()) else {
            continue;
        };

        let literal = variable_literal(schema, prepared, definition, value, &mut budget)?;
        inspect(prepared, definition, value, &literal)?;
        literals.entry(definition.name.clone()).or_insert(literal);
    }

    prepared.variable_literals = literals;
    Ok(())
}

fn validate_custom_scalar_value<C, D>(
    schema: &Valid<Schema>,
    ty: &Type,
    value: &JsonValue,
    literal: Option<&Value>,
    dispatcher: &D,
) -> Result<(), ScalarError>
where
    D: Dispatcher<C>,
{
    if value.is_null() {
        return Ok(());
    }

    let type_name = match ty {
        Type::List(item_type) | Type::NonNullList(item_type) => {
            if let Some(items) = value.as_array() {
                for (index, item_value) in items.iter().enumerate() {
                    let item_literal = match literal {
                        Some(Value::Variable(_)) => literal,
                        Some(Value::List(items)) => items.get(index).map(Node::as_ref),
                        _ => None,
                    };
                    validate_custom_scalar_value::<C, D>(
                        schema,
                        item_type,
                        item_value,
                        item_literal,
                        dispatcher,
                    )?;
                }
            }
            return Ok(());
        }
        Type::Named(name) | Type::NonNullNamed(name) => name,
    };

    match schema.types.get(type_name) {
        Some(ExtendedType::Scalar(scalar)) if !scalar.is_built_in() => match literal {
            Some(Value::Variable(_)) | None => {
                <D as Dispatcher<C>>::validate_custom_scalar_variable(
                    dispatcher,
                    type_name.as_str(),
                    value,
                )
            }
            Some(literal) => <D as Dispatcher<C>>::validate_custom_scalar_literal(
                dispatcher,
                type_name.as_str(),
                literal,
            ),
        },
        Some(ExtendedType::InputObject(input)) => {
            if let Some(object) = value.as_object() {
                let literal_fields = match literal {
                    Some(Value::Object(fields)) => first_object_fields(fields),
                    _ => HashMap::new(),
                };
                for (name, definition) in &input.fields {
                    if let Some(value) = object.get(name.as_str()) {
                        let field_literal = match literal {
                            Some(Value::Variable(_)) => literal,
                            Some(Value::Object(_)) => literal_fields
                                .get(name.as_str())
                                .map(|value| value.as_ref()),
                            _ => None,
                        };
                        validate_custom_scalar_value::<C, D>(
                            schema,
                            &definition.ty,
                            value,
                            field_literal,
                            dispatcher,
                        )?;
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn field_span(
    schema: &Valid<Schema>,
    object_type: &ObjectType,
    field: &Field,
    definition: &FieldDefinition,
    path: &[ResponseDataPathSegment],
    options: ExecutionOptions,
) -> Option<Span> {
    if field.name.as_str().starts_with("__") {
        return None;
    }
    let composite = matches!(
        schema.types.get(definition.ty.inner_named_type()),
        Some(ExtendedType::Object(_) | ExtendedType::Interface(_) | ExtendedType::Union(_))
    );
    (composite || options.trace_scalars).then(|| {
        Span::field(
            object_type.name.as_str(),
            field.name.as_str(),
            &telemetry::path_string(path),
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_root_field<'a, C, D>(
    schema: &'a Valid<Schema>,
    prepared: &'a PreparedRequest,
    object_type: &'a ObjectType,
    response_key: Name,
    fields: Vec<&'a Field>,
    introspection_data: &'a JsonMap,
    dispatcher: &'a D,
    context: &'a C,
    options: ExecutionOptions,
) -> (Name, Option<CompletionResult>, Vec<GraphQLError>)
where
    C: Sync,
    D: Dispatcher<C> + Sync,
{
    let field = fields[0];
    if matches!(field.name.as_str(), "__schema" | "__type") {
        return (
            response_key.clone(),
            introspection_data
                .get(response_key.as_str())
                .cloned()
                .map(Ok),
            Vec::new(),
        );
    }
    if prepared.execution_budget.is_exceeded() {
        return (response_key, Some(Err(PropagateNull)), Vec::new());
    }

    let path = vec![ResponseDataPathSegment::Field(response_key.clone())];
    let mut errors = Vec::new();
    let definition = match schema.type_field(object_type.name.as_str(), field.name.as_str()) {
        Ok(definition) => definition,
        Err(_) => {
            telemetry::record_error(&path, "necrassrs.result_error");
            errors.push(*new_execution_error(
                prepared,
                &path,
                format!("Could not resolve field definition '{}'.", field.name),
                field.name.location(),
            ));

            return (response_key, Some(Err(PropagateNull)), errors);
        }
    };

    let field_span = field_span(schema, object_type, field, definition, &path, options);
    telemetry::run(field_span, async move {
        let mut errors = errors;

        let (value, has_error) = match field.name.as_str() {
            "__typename" => (
                ResolvedValue::Json(JsonValue::from(
                    prepared.operation.selection_set.ty.as_str(),
                )),
                false,
            ),
            _ => match field_arguments(schema, prepared, &path, field, definition) {
                Ok(arguments) => {
                    let selection = child_selection(schema, prepared, &fields, definition);
                    match dispatcher
                        .resolve_with_selection(
                            context,
                            FieldCoordinate {
                                parent_type: object_type.name.as_str(),
                                field: field.name.as_str(),
                            },
                            &arguments.values,
                            &arguments.literals,
                            &selection,
                        )
                        .await
                    {
                        Ok(value) => (value, false),
                        Err(error) => {
                            telemetry::record_error(&path, "necrassrs.resolver_error");
                            errors.push(*resolver_error_to_graphql_error(
                                prepared, &fields, &path, error,
                            ));
                            (ResolvedValue::Json(JsonValue::Null), true)
                        }
                    }
                }
                Err(error) => {
                    telemetry::record_error(&path, "necrassrs.argument_error");
                    errors.push(*error);
                    (ResolvedValue::Json(JsonValue::Null), true)
                }
            },
        };

        if has_error
            && matches!(&value, ResolvedValue::Json(value) if value.is_null())
            && definition.ty.is_non_null()
        {
            return (response_key, Some(Err(PropagateNull)), errors);
        }

        let value = complete_value(
            schema,
            prepared,
            &fields,
            &definition.ty,
            value,
            context,
            &path,
            &mut errors,
            options,
        )
        .await;

        (response_key, Some(value), errors)
    })
    .await
}

fn resolver_error_to_graphql_error(
    prepared: &PreparedRequest,
    fields: &[&Field],
    path: &[ResponseDataPathSegment],
    resolver_error: ResolverError,
) -> Box<GraphQLError> {
    let ResolverError {
        message,
        extensions,
    } = resolver_error;

    let mut error = new_field_execution_error(prepared, fields, path, message);

    error.extensions = extensions.unwrap_or_default();

    error
}

fn collect_fields<'a>(
    schema: &Valid<Schema>,
    prepared: &'a PreparedRequest,
) -> IndexMap<Name, Vec<&'a Field>> {
    let mut fields = IndexMap::default();
    let mut visited_fragments = HashSet::default();
    let object_type = schema
        .get_object(prepared.operation.selection_set.ty.as_str())
        .expect("validated operation root must be an object");

    collect_selections(
        schema,
        object_type,
        prepared,
        &prepared.operation.selection_set.selections,
        &mut visited_fragments,
        &mut fields,
    );

    fields
}

fn collect_selections<'a>(
    schema: &Valid<Schema>,
    object_type: &ObjectType,
    prepared: &'a PreparedRequest,
    selections: &'a [Selection],
    visited_fragments: &mut HashSet<&'a Name>,
    fields: &mut IndexMap<Name, Vec<&'a Field>>,
) {
    selections
        .iter()
        .filter(|selection| should_include(selection, &prepared.variables))
        .for_each(|selection| match selection {
            Selection::Field(field) => {
                fields
                    .entry(field.response_key().clone())
                    .or_default()
                    .push(field);
            }
            Selection::FragmentSpread(spread) => {
                if visited_fragments.insert(&spread.fragment_name)
                    && let Some(fragment) = prepared.document.fragments.get(&spread.fragment_name)
                    && does_fragment_type_apply(schema, object_type, fragment.type_condition())
                {
                    collect_selections(
                        schema,
                        object_type,
                        prepared,
                        &fragment.selection_set.selections,
                        visited_fragments,
                        fields,
                    );
                }
            }
            Selection::InlineFragment(fragment) => {
                if fragment.type_condition.as_ref().is_none_or(|condition| {
                    does_fragment_type_apply(schema, object_type, condition)
                }) {
                    collect_selections(
                        schema,
                        object_type,
                        prepared,
                        &fragment.selection_set.selections,
                        visited_fragments,
                        fields,
                    );
                }
            }
        });
}

fn does_fragment_type_apply(
    schema: &Valid<Schema>,
    object_type: &ObjectType,
    condition: &Name,
) -> bool {
    match schema.types.get(condition) {
        Some(ExtendedType::Object(_)) => condition == &object_type.name,
        Some(ExtendedType::Interface(_)) => object_type.implements_interfaces.contains(condition),
        Some(ExtendedType::Union(union)) => union.members.contains(&object_type.name),
        _ => false,
    }
}

fn child_selection(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    definition: &FieldDefinition,
) -> crate::Selection {
    let named_type = definition.ty.inner_named_type();
    let possible_objects: Vec<&ObjectType> = match schema.types.get(named_type) {
        Some(ExtendedType::Object(object)) => vec![object],
        Some(ExtendedType::Interface(_)) => schema
            .types
            .values()
            .filter_map(|ty| match ty {
                ExtendedType::Object(object)
                    if object.implements_interfaces.contains(named_type) =>
                {
                    Some(object.as_ref())
                }
                _ => None,
            })
            .collect(),
        Some(ExtendedType::Union(union)) => union
            .members
            .iter()
            .filter_map(|member| schema.get_object(member.as_str()).map(AsRef::as_ref))
            .collect(),
        _ => return crate::Selection::empty(),
    };

    let mut entries = Vec::new();
    for object_type in possible_objects {
        let mut subfields = IndexMap::default();
        let mut visited_fragments = HashSet::default();
        for field in fields {
            collect_selections(
                schema,
                object_type,
                prepared,
                &field.selection_set.selections,
                &mut visited_fragments,
                &mut subfields,
            );
        }
        for collected in subfields.values() {
            let field_name = collected[0].name.as_str();
            if !field_name.starts_with("__") {
                entries.push((object_type.name.as_str().to_owned(), field_name.to_owned()));
            }
        }
    }
    crate::Selection::from_entries(entries)
}

#[derive(Debug, Default)]
struct CoercedArguments {
    values: JsonMap,
    literals: ScalarLiteralMap,
}

type CachedArguments = Result<(Arc<CoercedArguments>, usize), Box<GraphQLError>>;

/// Request-scoped field argument cache and work budget.
///
/// Entries are keyed by the addresses of the selected field node and its field
/// definition, which stay fixed while the prepared document and schema are
/// borrowed. List items that select the same field therefore share one coerced
/// argument map. Successful entries are inserted only after their first charge
/// fits, so retained argument values never exceed the limit.
///
/// Before coercing a field for the first time, the variables its arguments
/// reference are checked against the remaining budget. Coerced arguments contain
/// those variable values unchanged, so their size is a lower bound and a field
/// that cannot fit is rejected without copying them.
///
/// Coercion itself charges every value node as it is built (see [`InputBudget`]),
/// so input object defaults that expand a small literal into a large value stop
/// at the remaining budget. A coercion that fails, including by running out of
/// budget, still charges the work it did before failing: aliases are separate
/// field nodes that do not share cache entries, and charging nothing would let
/// each of them repeat the abandoned work.
#[derive(Debug)]
pub(crate) struct ArgumentWork {
    limit: usize,
    depth_limit: usize,
    used: AtomicUsize,
    variable_sizes: HashMap<Name, usize>,
    variable_depths: HashMap<Name, usize>,
    cache: Mutex<HashMap<(usize, usize), CachedArguments>>,
    empty: Arc<CoercedArguments>,
}

impl Default for ArgumentWork {
    fn default() -> Self {
        Self::new(
            DEFAULT_ARGUMENT_WORK_LIMIT,
            reed_compiler::request::DEFAULT_VARIABLE_DEPTH_LIMIT,
            &JsonMap::new(),
        )
    }
}

impl ArgumentWork {
    pub(crate) fn new(limit: usize, depth_limit: usize, variables: &JsonMap) -> Self {
        let name = |name: &str| Name::new_unchecked(name);
        Self {
            limit,
            depth_limit,
            used: AtomicUsize::new(0),
            variable_sizes: variables
                .iter()
                .map(|(key, value)| (name(key.as_str()), input_work::value(value)))
                .collect(),
            variable_depths: variables
                .iter()
                .map(|(key, value)| (name(key.as_str()), input_work::depth(value)))
                .collect(),
            cache: Mutex::default(),
            empty: Arc::default(),
        }
    }

    fn reset_usage(&self) {
        self.used.store(0, Ordering::Relaxed);
    }

    /// Work left in the budget.
    fn available(&self) -> usize {
        self.limit.saturating_sub(self.used.load(Ordering::Relaxed))
    }

    /// Charges `work` already done, up to the limit, even if it does not fit.
    fn consume(&self, work: usize) {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let charged = used.saturating_add(work).min(self.limit).max(used);
            match self.used.compare_exchange_weak(
                used,
                charged,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(current) => used = current,
            }
        }
    }

    /// Whether `work` more values fit in the remaining budget, without charging them.
    fn fits(&self, work: usize) -> bool {
        self.used
            .load(Ordering::Relaxed)
            .checked_add(work)
            .is_some_and(|total| total <= self.limit)
    }

    /// Adds `work` to the budget if the total stays within the limit.
    fn charge(&self, work: usize) -> bool {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(total) = used.checked_add(work).filter(|total| *total <= self.limit) else {
                return false;
            };
            match self
                .used
                .compare_exchange_weak(used, total, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(current) => used = current,
            }
        }
    }

    fn cache(&self) -> MutexGuard<'_, HashMap<(usize, usize), CachedArguments>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sums the sizes of the variables referenced anywhere in `value`.
    fn referenced_variable_size(&self, value: &Value) -> usize {
        let mut size = 0usize;
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            match value {
                Value::Variable(name) => {
                    size = size.saturating_add(self.variable_sizes.get(name).copied().unwrap_or(0));
                }
                Value::List(items) => pending.extend(items.iter().map(|item| &**item)),
                Value::Object(fields) => pending.extend(fields.iter().map(|(_, value)| &**value)),
                _ => {}
            }
        }
        size
    }
}

/// Returns the coerced arguments for one resolver call, charging them to the
/// request's argument work budget.
fn field_arguments(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    path: &[ResponseDataPathSegment],
    field: &Field,
    field_definition: &FieldDefinition,
) -> Result<Arc<CoercedArguments>, Box<GraphQLError>> {
    let work = &prepared.argument_work;
    if field_definition.arguments.is_empty() {
        return Ok(work.empty.clone());
    }

    let key = (
        std::ptr::from_ref(field) as usize,
        std::ptr::from_ref(field_definition) as usize,
    );
    let cached = work.cache().get(&key).cloned();
    let (arguments, size, inserted) = match cached {
        Some(Ok((arguments, size))) => (arguments, size, true),
        Some(Err(mut error)) => {
            error.path = path.to_vec();
            return Err(error);
        }
        None => {
            let minimum = field.arguments.iter().fold(0usize, |size, argument| {
                size.saturating_add(work.referenced_variable_size(&argument.value))
            });
            if !work.fits(minimum) {
                return Err(argument_work_limit_error(prepared, path, field, work.limit));
            }
            let mut budget = InputBudget::new(work, work.available());
            match coerce_argument_values(
                schema,
                prepared,
                path,
                field,
                field_definition,
                &mut budget,
            ) {
                Ok(arguments) => (Arc::new(arguments), budget.used, false),
                Err(_) if budget.exceeded => {
                    work.consume(budget.used);
                    return Err(argument_work_limit_error(prepared, path, field, work.limit));
                }
                Err(error) => {
                    work.consume(budget.used);
                    work.cache().insert(key, Err(error.clone()));
                    return Err(error);
                }
            }
        }
    };

    if !work.charge(size) {
        return Err(argument_work_limit_error(prepared, path, field, work.limit));
    }
    if !inserted {
        work.cache().insert(key, Ok((arguments.clone(), size)));
    }
    Ok(arguments)
}

fn argument_work_limit_error(
    prepared: &PreparedRequest,
    path: &[ResponseDataPathSegment],
    field: &Field,
    limit: usize,
) -> Box<GraphQLError> {
    new_execution_error(
        prepared,
        path,
        format!(
            "Argument work limit exceeded: resolving '{}' would pass more than {limit} units of argument work in this response.",
            field.name
        ),
        field.name.location(),
    )
}

/// Work and depth budget for one coercion of argument or variable literal values.
///
/// Every value node is charged as it is built, with the weights Reed uses for
/// variable coercion, so `used` equals `input_work::value` of the coerced
/// values. Coercion stops at the first node that does not fit in `available`
/// or nests deeper than the depth limit.
struct InputBudget<'a> {
    work: &'a ArgumentWork,
    available: usize,
    used: usize,
    /// Set when coercion stopped because `available` ran out.
    exceeded: bool,
}

impl<'a> InputBudget<'a> {
    fn new(work: &'a ArgumentWork, available: usize) -> Self {
        Self {
            work,
            available,
            used: 0,
            exceeded: false,
        }
    }

    fn charge(
        &mut self,
        prepared: &PreparedRequest,
        path: &[ResponseDataPathSegment],
        location: Option<SourceSpan>,
        work: usize,
    ) -> Result<(), Box<GraphQLError>> {
        match self.used.checked_add(work) {
            Some(used) if used <= self.available => {
                self.used = used;
                Ok(())
            }
            _ => {
                self.exceeded = true;
                Err(new_execution_error(
                    prepared,
                    path,
                    format!(
                        "Argument work limit exceeded: input values would need more than {} units of argument work.",
                        self.work.limit
                    ),
                    location,
                ))
            }
        }
    }

    /// Fails if a value nesting `levels` arrays and objects, inside `depth`
    /// enclosing ones, would exceed the depth limit.
    fn check_depth(
        &self,
        prepared: &PreparedRequest,
        path: &[ResponseDataPathSegment],
        location: Option<SourceSpan>,
        depth: usize,
        levels: usize,
    ) -> Result<(), Box<GraphQLError>> {
        if depth.saturating_add(levels) <= self.work.depth_limit {
            return Ok(());
        }
        Err(new_execution_error(
            prepared,
            path,
            format!(
                "input value is nested more than {} levels deep",
                self.work.depth_limit
            ),
            location,
        ))
    }

    /// Charges an array or object inside `depth` enclosing arrays and objects.
    fn enter_container(
        &mut self,
        prepared: &PreparedRequest,
        path: &[ResponseDataPathSegment],
        location: Option<SourceSpan>,
        depth: usize,
    ) -> Result<(), Box<GraphQLError>> {
        self.check_depth(prepared, path, location, depth, 1)?;
        self.charge(prepared, path, location, input_work::CONTAINER)
    }

    /// Charges a coerced variable value copied into an argument inside `depth`
    /// enclosing arrays and objects.
    fn variable(
        &mut self,
        prepared: &PreparedRequest,
        path: &[ResponseDataPathSegment],
        location: Option<SourceSpan>,
        name: &str,
        depth: usize,
    ) -> Result<(), Box<GraphQLError>> {
        let levels = self.work.variable_depths.get(name).copied().unwrap_or(0);
        self.check_depth(prepared, path, location, depth, levels)?;
        let size = self.work.variable_sizes.get(name).copied().unwrap_or(0);
        self.charge(prepared, path, location, size)
    }
}

fn coerce_argument_values(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    path: &[ResponseDataPathSegment],
    field: &Field,
    field_definition: &FieldDefinition,
    budget: &mut InputBudget<'_>,
) -> Result<CoercedArguments, Box<GraphQLError>> {
    field_definition.arguments.iter().try_fold(
        CoercedArguments::default(),
        |mut coerced, definition| {
            let argument_value = field
                .specified_argument_by_name(definition.name.as_str())
                .or(definition.default_value.as_ref());
            let Some(argument_value) = argument_value else {
                if definition.ty.is_non_null() {
                    return Err(new_execution_error(
                        prepared,
                        path,
                        format!("missing value for required argument '{}'", definition.name),
                        definition.location(),
                    ));
                }

                return Ok(coerced);
            };

            let (value, literal) = if let Some(variable_name) = argument_value.as_variable() {
                match prepared.variables.get(variable_name.as_str()) {
                    Some(variable_value)
                        if variable_value.is_null() && definition.ty.is_non_null() =>
                    {
                        return Err(new_execution_error(
                            prepared,
                            path,
                            format!("null value for non-null argument '{}'", definition.name),
                            argument_value.location(),
                        ));
                    }
                    Some(variable_value) => {
                        budget.variable(
                            prepared,
                            path,
                            argument_value.location(),
                            variable_name,
                            0,
                        )?;
                        let literal = prepared
                            .variable_literals
                            .get(variable_name)
                            .expect("coerced variable must have a prepared literal");
                        (variable_value.clone(), literal.as_ref().clone())
                    }
                    None => match definition.default_value.as_ref() {
                        Some(default_value) => {
                            let (value, literal) = coerce_input_value(
                                schema,
                                prepared,
                                path,
                                &definition.ty,
                                default_value,
                                budget,
                                0,
                            )?;
                            (value, literal.as_ref().clone())
                        }
                        None if definition.ty.is_non_null() => {
                            return Err(new_execution_error(
                                prepared,
                                path,
                                format!(
                                    "missing value for required argument '{}'",
                                    definition.name
                                ),
                                argument_value.location(),
                            ));
                        }
                        None => return Ok(coerced),
                    },
                }
            } else {
                let (value, literal) = coerce_input_value(
                    schema,
                    prepared,
                    path,
                    &definition.ty,
                    argument_value,
                    budget,
                    0,
                )?;
                (value, literal.as_ref().clone())
            };

            coerced.values.insert(definition.name.as_str(), value);
            coerced
                .literals
                .insert(definition.name.as_str().to_owned(), literal);
            Ok(coerced)
        },
    )
}

/// Indexes object literal fields by name in one pass. Validation rejects duplicate
/// names before execution; if one remains, the first occurrence wins, as a linear
/// search would return.
fn first_object_fields(fields: &[(Name, Node<Value>)]) -> HashMap<&str, &Node<Value>> {
    let mut indexed = HashMap::with_capacity(fields.len());
    for (name, value) in fields {
        indexed.entry(name.as_str()).or_insert(value);
    }
    indexed
}

/// Coerces a GraphQL literal and returns the value with its literal form.
///
/// `depth` counts the arrays and objects enclosing `value` in the argument.
/// Input object fields missing from a literal are filled from their default
/// values, recursively, and every node built is charged to `budget`.
fn coerce_input_value(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    path: &[ResponseDataPathSegment],
    ty: &Type,
    value: &Node<Value>,
    budget: &mut InputBudget<'_>,
    depth: usize,
) -> Result<(JsonValue, Node<Value>), Box<GraphQLError>> {
    if let Some(variable_name) = value.as_variable() {
        return match prepared.variables.get(variable_name.as_str()) {
            Some(variable_value) if variable_value.is_null() && ty.is_non_null() => {
                Err(new_execution_error(
                    prepared,
                    path,
                    format!("null variable '${variable_name}' for non-null type '{ty}'"),
                    value.location(),
                ))
            }
            Some(variable_value) => {
                budget.variable(prepared, path, value.location(), variable_name, depth)?;
                Ok((variable_value.clone(), value.clone()))
            }
            None if ty.is_non_null() => Err(new_execution_error(
                prepared,
                path,
                format!("missing variable '${variable_name}' for non-null type '{ty}'"),
                value.location(),
            )),
            None => {
                budget.charge(prepared, path, value.location(), input_work::SCALAR)?;
                Ok((JsonValue::Null, value.clone()))
            }
        };
    }

    if value.is_null() {
        return if ty.is_non_null() {
            Err(new_execution_error(
                prepared,
                path,
                format!("null value for non-null type '{ty}'"),
                value.location(),
            ))
        } else {
            budget.charge(prepared, path, value.location(), input_work::SCALAR)?;
            Ok((JsonValue::Null, value.clone()))
        };
    }

    let type_name = match ty {
        Type::List(inner) | Type::NonNullList(inner) => {
            budget.enter_container(prepared, path, value.location(), depth)?;
            let coerced = value
                .as_list()
                .unwrap_or(std::slice::from_ref(value))
                .iter()
                .map(|value| {
                    coerce_input_value(schema, prepared, path, inner, value, budget, depth + 1)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let (values, literals): (Vec<_>, Vec<_>) = coerced.into_iter().unzip();

            return Ok((values.into(), Node::new(Value::List(literals))));
        }
        Type::Named(name) | Type::NonNullNamed(name) => name,
    };

    if type_name.as_str() == "ID"
        && let Value::Int(integer) = value.as_ref()
    {
        let coerced = JsonValue::from(integer.as_str());
        budget.charge(prepared, path, value.location(), input_work::node(&coerced))?;
        return Ok((coerced, value.clone()));
    }

    if let Some(ExtendedType::InputObject(input)) = schema.types.get(type_name) {
        let object = value.as_object().ok_or_else(|| {
            new_execution_error(
                prepared,
                path,
                format!("could not coerce value to input object '{type_name}'"),
                value.location(),
            )
        })?;
        budget.enter_container(prepared, path, value.location(), depth)?;

        let specified_fields = first_object_fields(object);
        let (values, literals) = input.fields.iter().try_fold(
            (JsonMap::new(), Vec::new()),
            |(mut coerced, mut literals), (name, definition)| {
                let specified = specified_fields.get(name.as_str()).copied();
                let value = match specified {
                    Some(value)
                        if value.as_variable().is_some_and(|variable_name| {
                            !prepared.variables.contains_key(variable_name.as_str())
                        }) =>
                    {
                        definition.default_value.as_ref()
                    }
                    Some(value) => Some(value),
                    None => definition.default_value.as_ref(),
                };

                match value {
                    Some(value) => {
                        budget.charge(
                            prepared,
                            path,
                            value.location(),
                            input_work::OBJECT_FIELD,
                        )?;
                        let (value, literal) = coerce_input_value(
                            schema,
                            prepared,
                            path,
                            &definition.ty,
                            value,
                            budget,
                            depth + 1,
                        )?;
                        coerced.insert(name.as_str(), value);
                        literals.push((name.clone(), literal));
                    }
                    None if definition.ty.is_non_null() => {
                        return Err(new_execution_error(
                            prepared,
                            path,
                            format!("missing value for required input field '{type_name}.{name}'"),
                            definition.location(),
                        ));
                    }
                    None => {}
                }

                Ok((coerced, literals))
            },
        )?;

        return Ok((values.into(), Node::new(Value::Object(literals))));
    }

    if schema.types.get(type_name).is_some_and(
        |definition| matches!(definition, ExtendedType::Scalar(scalar) if !scalar.is_built_in()),
    ) {
        let coerced = match value.as_ref() {
            Value::String(value) => value.clone(),
            Value::Enum(value) => value.as_str().to_owned(),
            value => value.to_string(),
        };
        let coerced = JsonValue::from(coerced);
        budget.charge(prepared, path, value.location(), input_work::node(&coerced))?;
        return Ok((coerced, value.clone()));
    }

    let coerced = input_literal_to_json(value)
        .map_err(|error| new_execution_error(prepared, path, error.message, error.location))?;
    budget.check_depth(
        prepared,
        path,
        value.location(),
        depth,
        input_work::depth(&coerced),
    )?;
    budget.charge(
        prepared,
        path,
        value.location(),
        input_work::value(&coerced),
    )?;
    Ok((coerced, value.clone()))
}

fn variable_literal(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    definition: &reed_compiler::ast::VariableDefinition,
    value: &JsonValue,
    budget: &mut InputBudget<'_>,
) -> Result<Node<Value>, Box<GraphQLError>> {
    match prepared.provided_variables.get(definition.name.as_str()) {
        Some(provided) => variable_value_literal(
            schema,
            prepared,
            &definition.ty,
            provided,
            value,
            &definition.name,
            budget,
            0,
        ),
        None => match definition.default_value.as_ref() {
            Some(default) => {
                coerce_input_value(schema, prepared, &[], &definition.ty, default, budget, 0)
                    .map(|(_, v)| v)
            }
            None => Ok(Node::new(Value::Variable(definition.name.clone()))),
        },
    }
}

/// Builds the GraphQL literal of a coerced variable value.
///
/// Provided parts mirror the coerced value; input object fields filled from
/// default values are coerced again from their default literals, charged to
/// `budget`.
#[allow(clippy::too_many_arguments)]
fn variable_value_literal(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    ty: &Type,
    provided: &JsonValue,
    coerced: &JsonValue,
    variable_name: &Name,
    budget: &mut InputBudget<'_>,
    depth: usize,
) -> Result<Node<Value>, Box<GraphQLError>> {
    let marker = || Node::new(Value::Variable(variable_name.clone()));
    if provided.is_null() || coerced.is_null() {
        return Ok(marker());
    }

    let type_name = match ty {
        Type::List(inner) | Type::NonNullList(inner) => {
            let Some(items) = coerced.as_array() else {
                return Ok(marker());
            };
            let literals = items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let provided = provided
                        .as_array()
                        .and_then(|items| items.get(index))
                        .unwrap_or(provided);
                    variable_value_literal(
                        schema,
                        prepared,
                        inner,
                        provided,
                        item,
                        variable_name,
                        budget,
                        depth + 1,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Node::new(Value::List(literals)));
        }
        Type::Named(name) | Type::NonNullNamed(name) => name,
    };

    let Some(ExtendedType::InputObject(input)) = schema.types.get(type_name) else {
        return Ok(marker());
    };
    let Some(object) = coerced.as_object() else {
        return Ok(marker());
    };
    let provided = provided.as_object();
    let fields = input
        .fields
        .iter()
        .filter_map(|(name, field)| {
            let coerced = object.get(name.as_str())?;
            Some(
                match provided.and_then(|object| object.get(name.as_str())) {
                    Some(provided) => variable_value_literal(
                        schema,
                        prepared,
                        &field.ty,
                        provided,
                        coerced,
                        variable_name,
                        budget,
                        depth + 1,
                    ),
                    None => field
                        .default_value
                        .as_ref()
                        .map(|default| {
                            coerce_input_value(
                                schema,
                                prepared,
                                &[],
                                &field.ty,
                                default,
                                budget,
                                depth + 1,
                            )
                            .map(|(_, literal)| literal)
                        })
                        .unwrap_or_else(|| Ok(marker())),
                }
                .map(|literal| (name.clone(), literal)),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Node::new(Value::Object(fields)))
}

fn new_execution_error(
    prepared: &PreparedRequest,
    path: &[ResponseDataPathSegment],
    message: impl Into<String>,
    location: Option<SourceSpan>,
) -> Box<GraphQLError> {
    let mut error = GraphQLError::new(message, location, &prepared.document.sources);

    error.path = path.to_vec();

    Box::new(error)
}

fn new_field_execution_error(
    prepared: &PreparedRequest,
    fields: &[&Field],
    path: &[ResponseDataPathSegment],
    message: impl Into<String>,
) -> Box<GraphQLError> {
    let mut error = new_execution_error(prepared, path, message, fields[0].name.location());
    error
        .locations
        .extend(fields[1..].iter().filter_map(|field| {
            field
                .name
                .location()?
                .line_column(&prepared.document.sources)
        }));
    error
}

struct PropagateNull;

type CompletionResult = Result<JsonValue, PropagateNull>;
type CompletionFuture<'a> =
    ::core::pin::Pin<Box<dyn Future<Output = CompletionResult> + Send + 'a>>;

#[allow(clippy::too_many_arguments)]
fn complete_value<'a, C>(
    schema: &'a Valid<Schema>,
    prepared: &'a PreparedRequest,
    fields: &'a [&'a Field],
    ty: &'a Type,
    value: ResolvedValue<C>,
    context: &'a C,
    path: &'a [ResponseDataPathSegment],
    errors: &'a mut Vec<GraphQLError>,
    options: ExecutionOptions,
) -> CompletionFuture<'a>
where
    C: Sync + 'a,
{
    Box::pin(async move {
        if prepared.execution_budget.is_exceeded() {
            return Err(PropagateNull);
        }
        let field = fields[0];
        let value = match value {
            ResolvedValue::Error(error) => {
                telemetry::record_error(path, "necrassrs.result_error");
                errors.push(*resolver_error_to_graphql_error(
                    prepared, fields, path, error,
                ));
                return complete_null(ty);
            }
            value => value,
        };

        if matches!(&value, ResolvedValue::Json(value) if value.is_null()) {
            if ty.is_non_null() {
                telemetry::record_error(path, "necrassrs.result_error");
                errors.push(*new_field_execution_error(
                    prepared,
                    fields,
                    path,
                    format!(
                        "Cannot return null for non-nullable field '{}'.",
                        field.name
                    ),
                ));
            }
            return complete_null(ty);
        }

        match ty {
            Type::List(item_type) | Type::NonNullList(item_type) => {
                complete_list_value(
                    schema, prepared, fields, ty, item_type, value, context, path, errors, options,
                )
                .await
            }
            Type::Named(name) | Type::NonNullNamed(name) => {
                complete_named_value(
                    schema, prepared, fields, ty, name, value, context, path, errors, options,
                )
                .await
            }
        }
    })
}

fn complete_null(ty: &Type) -> CompletionResult {
    if ty.is_non_null() {
        Err(PropagateNull)
    } else {
        Ok(JsonValue::Null)
    }
}

#[allow(clippy::too_many_arguments)]
async fn complete_list_value<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    ty: &Type,
    item_type: &Type,
    value: ResolvedValue<C>,
    context: &C,
    path: &[ResponseDataPathSegment],
    errors: &mut Vec<GraphQLError>,
    options: ExecutionOptions,
) -> CompletionResult
where
    C: Sync,
{
    let field = fields[0];
    let length = match &value {
        ResolvedValue::List(values) => Some(values.len()),
        ResolvedValue::Json(JsonValue::Array(values)) => Some(values.len()),
        _ => None,
    };
    if length.is_some_and(|length| !prepared.execution_budget.charge_list_items(length)) {
        return Err(PropagateNull);
    }
    let values = match value {
        ResolvedValue::List(values) => values,
        ResolvedValue::Json(JsonValue::Array(values)) => {
            values.into_iter().map(ResolvedValue::Json).collect()
        }
        _ => {
            telemetry::record_error(path, "necrassrs.result_error");
            errors.push(*new_field_execution_error(
                prepared,
                fields,
                path,
                format!("Expected field '{}' to return a list.", field.name),
            ));
            return complete_null(ty);
        }
    };

    let results = join_all(values.into_iter().enumerate().map(|(index, value)| {
        let mut item_path = path.to_vec();
        item_path.push(ResponseDataPathSegment::ListIndex(index));

        async move {
            let mut item_errors = Vec::new();
            let item = complete_value(
                schema,
                prepared,
                fields,
                item_type,
                value,
                context,
                &item_path,
                &mut item_errors,
                options,
            )
            .await;
            (item, item_errors)
        }
    }))
    .await;

    let mut completed = Vec::with_capacity(results.len());
    let mut propagate_null = false;
    for (item, mut item_errors) in results {
        errors.append(&mut item_errors);
        match item {
            Ok(value) => completed.push(value),
            Err(PropagateNull) => propagate_null = true,
        }
    }

    if propagate_null {
        complete_null(ty)
    } else {
        Ok(completed.into())
    }
}

#[allow(clippy::too_many_arguments)]
async fn complete_named_value<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    ty: &Type,
    name: &Name,
    value: ResolvedValue<C>,
    context: &C,
    path: &[ResponseDataPathSegment],
    errors: &mut Vec<GraphQLError>,
    options: ExecutionOptions,
) -> CompletionResult
where
    C: Sync,
{
    if matches!(
        schema.types.get(name),
        Some(ExtendedType::Object(_) | ExtendedType::Interface(_) | ExtendedType::Union(_))
    ) {
        complete_object_value(
            schema, prepared, fields, ty, name, value, context, path, errors, options,
        )
        .await
    } else {
        complete_leaf_value(schema, prepared, fields, ty, name, value, path, errors)
    }
}

#[allow(clippy::too_many_arguments)]
async fn complete_object_value<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    ty: &Type,
    name: &Name,
    value: ResolvedValue<C>,
    context: &C,
    path: &[ResponseDataPathSegment],
    errors: &mut Vec<GraphQLError>,
    options: ExecutionOptions,
) -> CompletionResult
where
    C: Sync,
{
    let field = fields[0];
    let ResolvedValue::Object(object) = value else {
        telemetry::record_error(path, "necrassrs.result_error");
        errors.push(*new_field_execution_error(
            prepared,
            fields,
            path,
            format!("Expected field '{}' to return an Object value.", field.name),
        ));
        return complete_null(ty);
    };

    let Some(object_type) = schema.get_object(object.type_name()) else {
        telemetry::record_error(path, "necrassrs.result_error");
        errors.push(*new_field_execution_error(
            prepared,
            fields,
            path,
            format!("Unknown runtime Object type '{}'.", object.type_name()),
        ));
        return complete_null(ty);
    };

    if !does_fragment_type_apply(schema, object_type, name) {
        telemetry::record_error(path, "necrassrs.result_error");
        errors.push(*new_field_execution_error(
            prepared,
            fields,
            path,
            format!(
                "Runtime Object type '{}' is not valid for '{name}'.",
                object_type.name
            ),
        ));
        return complete_null(ty);
    }

    let mut subfields = IndexMap::default();
    let mut visited_fragments = HashSet::default();
    for field in fields {
        collect_selections(
            schema,
            object_type,
            prepared,
            &field.selection_set.selections,
            &mut visited_fragments,
            &mut subfields,
        );
    }

    if !prepared.execution_budget.charge_fields(subfields.len()) {
        return Err(PropagateNull);
    }

    let results = join_all(subfields.into_iter().map(|(response_key, fields)| {
        let mut field_path = path.to_vec();
        field_path.push(ResponseDataPathSegment::Field(response_key.clone()));
        complete_object_field(
            schema,
            prepared,
            response_key,
            fields,
            object.as_ref(),
            object_type,
            context,
            field_path,
            options,
        )
    }))
    .await;

    let mut completed = JsonMap::new();
    let mut propagate_null = false;
    for (response_key, field_value, mut field_errors) in results {
        errors.append(&mut field_errors);
        match field_value {
            Ok(value) => {
                completed.insert(response_key.as_str(), value);
            }
            Err(PropagateNull) => propagate_null = true,
        }
    }

    if propagate_null {
        complete_null(ty)
    } else {
        Ok(completed.into())
    }
}

#[allow(clippy::too_many_arguments)]
async fn complete_object_field<'a, C>(
    schema: &'a Valid<Schema>,
    prepared: &'a PreparedRequest,
    response_key: Name,
    fields: Vec<&'a Field>,
    object: &'a dyn ResolvedObject<C>,
    object_type: &'a ObjectType,
    context: &'a C,
    path: Vec<ResponseDataPathSegment>,
    options: ExecutionOptions,
) -> (Name, CompletionResult, Vec<GraphQLError>)
where
    C: Sync,
{
    let selected_field = fields[0];
    if prepared.execution_budget.is_exceeded() {
        return (response_key, Err(PropagateNull), Vec::new());
    }
    if selected_field.name.as_str() == "__typename" {
        return (
            response_key,
            Ok(JsonValue::from(object_type.name.as_str())),
            Vec::new(),
        );
    }

    let definition = schema
        .type_field(object_type.name.as_str(), selected_field.name.as_str())
        .expect("validated Object selection must have a field definition");
    let field_span = field_span(
        schema,
        object_type,
        selected_field,
        definition,
        &path,
        options,
    );
    telemetry::run(field_span, async move {
        let mut errors = Vec::new();
        let (field_value, has_error) = resolve_object_field(
            schema,
            prepared,
            &fields,
            definition,
            object,
            object_type,
            context,
            &path,
            &mut errors,
        )
        .await;

        if has_error
            && matches!(&field_value, ResolvedValue::Json(value) if value.is_null())
            && definition.ty.is_non_null()
        {
            return (response_key, Err(PropagateNull), errors);
        }

        let field_value = complete_value(
            schema,
            prepared,
            &fields,
            &definition.ty,
            field_value,
            context,
            &path,
            &mut errors,
            options,
        )
        .await;

        (response_key, field_value, errors)
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn resolve_object_field<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    definition: &FieldDefinition,
    object: &dyn ResolvedObject<C>,
    object_type: &ObjectType,
    context: &C,
    path: &[ResponseDataPathSegment],
    errors: &mut Vec<GraphQLError>,
) -> (ResolvedValue<C>, bool)
where
    C: Sync,
{
    let field = fields[0];
    let arguments = match field_arguments(schema, prepared, path, field, definition) {
        Ok(arguments) => arguments,
        Err(error) => {
            telemetry::record_error(path, "necrassrs.argument_error");
            errors.push(*error);
            return (ResolvedValue::Json(JsonValue::Null), true);
        }
    };

    let selection = child_selection(schema, prepared, fields, definition);
    match object
        .resolve_with_selection(
            context,
            FieldCoordinate {
                parent_type: object_type.name.as_str(),
                field: field.name.as_str(),
            },
            &arguments.values,
            &arguments.literals,
            &selection,
        )
        .await
    {
        Ok(value) => (value, false),
        Err(error) => {
            telemetry::record_error(path, "necrassrs.resolver_error");
            errors.push(*resolver_error_to_graphql_error(
                prepared, fields, path, error,
            ));
            (ResolvedValue::Json(JsonValue::Null), true)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn complete_leaf_value<C>(
    schema: &Valid<Schema>,
    prepared: &PreparedRequest,
    fields: &[&Field],
    ty: &Type,
    name: &Name,
    value: ResolvedValue<C>,
    path: &[ResponseDataPathSegment],
    errors: &mut Vec<GraphQLError>,
) -> CompletionResult {
    let field = fields[0];
    let ResolvedValue::Json(value) = value else {
        telemetry::record_error(path, "necrassrs.result_error");
        errors.push(*new_field_execution_error(
            prepared,
            fields,
            path,
            format!("Expected field '{}' to return a leaf value.", field.name),
        ));
        return complete_null(ty);
    };

    let message = match schema.types.get(name) {
        Some(ExtendedType::Scalar(_)) if valid_builtin_scalar(name, &value) => return Ok(value),
        Some(ExtendedType::Scalar(_)) if is_builtin_scalar(name) => {
            format!("Expected field '{}' to return a {name}.", field.name)
        }
        Some(ExtendedType::Scalar(_)) => return Ok(value),
        Some(ExtendedType::Enum(enum_type))
            if value
                .as_str()
                .is_some_and(|value| enum_type.values.contains_key(value)) =>
        {
            return Ok(value);
        }
        Some(ExtendedType::Enum(_)) => {
            format!(
                "Expected field '{}' to return a {name} enum value.",
                field.name
            )
        }
        Some(_) => format!("Result completion for type '{name}' is not supported."),
        None => format!("Unknown output type '{name}'."),
    };

    telemetry::record_error(path, "necrassrs.result_error");
    errors.push(*new_field_execution_error(prepared, fields, path, message));
    complete_null(ty)
}

fn valid_builtin_scalar(name: &Name, value: &JsonValue) -> bool {
    match name.as_str() {
        "Int" => value
            .as_i64()
            .is_some_and(|value| i32::try_from(value).is_ok()),
        "Float" => value.as_f64().is_some_and(f64::is_finite),
        "String" | "ID" => value.is_string(),
        "Boolean" => value.as_bool().is_some(),
        _ => false,
    }
}

fn is_builtin_scalar(name: &Name) -> bool {
    matches!(name.as_str(), "Int" | "Float" | "String" | "Boolean" | "ID")
}

/// Returns `None` when the directive is absent, otherwise whether its `if`
/// argument is `true` or a variable whose coerced value is `true`. A null or
/// missing variable value is not `true`.
fn directive_condition(selection: &Selection, name: &str, variables: &JsonMap) -> Option<bool> {
    let directive = selection.directives().get(name)?;
    let condition = directive
        .specified_argument_by_name("if")
        .is_some_and(|value| match value.as_ref() {
            Value::Boolean(value) => *value,
            Value::Variable(name) => variables
                .get(name.as_str())
                .is_some_and(|value| value.as_bool() == Some(true)),
            _ => false,
        });

    Some(condition)
}

/// CollectFields: skip when `@skip` is `true`; include under `@include` only
/// when it is `true`.
fn should_include(selection: &Selection, variables: &JsonMap) -> bool {
    directive_condition(selection, "skip", variables) != Some(true)
        && directive_condition(selection, "include", variables).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use std::{
        future::{Future, pending, poll_fn},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        task::Poll,
        time::Duration,
    };

    use crate::{FieldCoordinate, Request, ResolvedValue, ResolverError, request::prepare_request};
    use reed_compiler::{
        Schema,
        response::{
            JsonMap, JsonValue, ResponseDataPathSegment,
            serde_json_bytes::{json, to_value},
        },
    };
    use tokio::sync::Barrier;

    struct TestContext<'a> {
        greeting: &'a str,
    }

    struct TestDispatcher;

    struct FailingDispatcher;

    struct NullDispatcher;

    struct ValueDispatcher(JsonValue);

    struct InvalidAbstractDispatcher(&'static str);

    struct InvalidAbstractObject(&'static str);

    struct CountingDispatcher(AtomicUsize);

    struct CountingFailingDispatcher(AtomicUsize);

    struct RecoveringDispatcher(AtomicUsize);

    struct OrderingDispatcher(Mutex<Vec<String>>);

    struct ConcurrentDispatcher {
        barrier: Arc<Barrier>,
    }

    enum ConcurrentObject {
        Siblings {
            barrier: Arc<Barrier>,
            fail_first: bool,
        },
        Item {
            barrier: Arc<Barrier>,
            index: usize,
        },
    }

    struct PendingDispatcher {
        started: AtomicUsize,
        dropped: AtomicUsize,
    }

    struct DropCounter<'a>(&'a AtomicUsize);

    impl Drop for DropCounter<'_> {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct MergedObjectDispatcher {
        viewer_calls: AtomicUsize,
        friend_calls: Arc<AtomicUsize>,
    }

    struct MergedObject {
        name: &'static str,
        id: &'static str,
        friend_calls: Arc<AtomicUsize>,
    }

    impl<'context> super::Dispatcher<TestContext<'context>> for TestDispatcher {
        async fn resolve<'a>(
            &'a self,
            context: &'a TestContext<'context>,
            coordinate: FieldCoordinate<'a>,
            arguments: &'a JsonMap,
        ) -> Result<ResolvedValue<TestContext<'context>>, ResolverError> {
            tokio::task::yield_now().await;

            assert_eq!(coordinate.field, "hello");

            let name = arguments.get("name").and_then(JsonValue::as_str).unwrap();

            Ok(ResolvedValue::Json(json!(format!(
                "{}, {name}",
                context.greeting
            ))))
        }
    }

    impl super::Dispatcher<()> for FailingDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            Err(ResolverError::new("Greeting failed.").with_extension("code", "GREETING_FAILED"))
        }
    }

    impl super::Dispatcher<()> for NullDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            Ok(ResolvedValue::Json(JsonValue::Null))
        }
    }

    impl super::Dispatcher<()> for ValueDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            Ok(ResolvedValue::Json(self.0.clone()))
        }
    }

    impl super::Dispatcher<()> for InvalidAbstractDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            Ok(ResolvedValue::Object(Box::new(InvalidAbstractObject(
                self.0,
            ))))
        }
    }

    impl crate::ResolvedObject<()> for InvalidAbstractObject {
        fn type_name(&self) -> &'static str {
            self.0
        }

        fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> ::core::pin::Pin<
            Box<
                dyn ::core::future::Future<Output = Result<ResolvedValue, ResolverError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async { panic!("invalid abstract Object fields must not execute") })
        }
    }

    impl super::Dispatcher<()> for CountingDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            self.0.fetch_add(1, Ordering::Relaxed);

            Ok(ResolvedValue::Json(json!("unexpected resolver call")))
        }
    }

    impl super::Dispatcher<()> for CountingFailingDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            self.0.fetch_add(1, Ordering::Relaxed);

            Err(ResolverError::new("Greeting failed.").with_extension("code", "GREETING_FAILED"))
        }
    }

    impl super::Dispatcher<()> for RecoveringDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                Err(ResolverError::new("Greeting failed."))
            } else {
                Ok(ResolvedValue::Json(json!("Hello")))
            }
        }
    }

    impl super::Dispatcher<()> for OrderingDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            // Yielding between start and end exposes any overlap between fields.
            self.0
                .lock()
                .unwrap()
                .push(format!("start {}", coordinate.field));
            tokio::task::yield_now().await;
            self.0
                .lock()
                .unwrap()
                .push(format!("end {}", coordinate.field));
            Ok(ResolvedValue::Json(json!(coordinate.field)))
        }
    }

    impl super::Dispatcher<()> for ConcurrentDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            match (coordinate.parent_type, coordinate.field) {
                ("Query", "first" | "second") => {
                    self.barrier.wait().await;
                    Ok(ResolvedValue::Json(json!(coordinate.field)))
                }
                ("Query", "nested") => Ok(ResolvedValue::Object(Box::new(
                    ConcurrentObject::Siblings {
                        barrier: Arc::clone(&self.barrier),
                        fail_first: true,
                    },
                ))),
                ("Query", "items") => Ok(ResolvedValue::List(
                    (0..3)
                        .map(|index| {
                            ResolvedValue::Object(Box::new(ConcurrentObject::Item {
                                barrier: Arc::clone(&self.barrier),
                                index,
                            }))
                        })
                        .collect(),
                )),
                ("Mutation", "update") => Ok(ResolvedValue::Object(Box::new(
                    ConcurrentObject::Siblings {
                        barrier: Arc::clone(&self.barrier),
                        fail_first: false,
                    },
                ))),
                _ => Err(ResolverError::new(format!(
                    "Unknown {} field '{}'",
                    coordinate.parent_type, coordinate.field
                ))),
            }
        }
    }

    impl crate::ResolvedObject<()> for ConcurrentObject {
        fn type_name(&self) -> &'static str {
            match self {
                Self::Siblings { .. } => "Nested",
                Self::Item { .. } => "Item",
            }
        }

        fn resolve<'a>(
            &'a self,
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> ::core::pin::Pin<
            Box<
                dyn ::core::future::Future<Output = Result<ResolvedValue, ResolverError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                match self {
                    Self::Siblings {
                        barrier,
                        fail_first,
                    } => {
                        barrier.wait().await;
                        if *fail_first && coordinate.field == "first" {
                            Err(ResolverError::new("Nested field failed.")
                                .with_extension("code", "NESTED_FAILED"))
                        } else {
                            Ok(ResolvedValue::Json(json!(coordinate.field)))
                        }
                    }
                    Self::Item { barrier, index } => {
                        barrier.wait().await;
                        if index % 2 == 0 {
                            Err(ResolverError::new(format!("Item {index} failed."))
                                .with_extension("code", "ITEM_FAILED"))
                        } else {
                            Ok(ResolvedValue::Json(json!(*index)))
                        }
                    }
                }
            })
        }
    }

    impl super::Dispatcher<()> for PendingDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            _coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            self.started.fetch_add(1, Ordering::Relaxed);
            let _drop_counter = DropCounter(&self.dropped);
            pending().await
        }
    }

    impl super::Dispatcher<()> for MergedObjectDispatcher {
        async fn resolve<'a>(
            &'a self,
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> Result<ResolvedValue, ResolverError> {
            assert_eq!(
                coordinate,
                FieldCoordinate {
                    parent_type: "Query",
                    field: "viewer",
                }
            );
            self.viewer_calls.fetch_add(1, Ordering::Relaxed);

            Ok(ResolvedValue::Object(Box::new(MergedObject {
                name: "Viewer",
                id: "viewer-id",
                friend_calls: Arc::clone(&self.friend_calls),
            })))
        }
    }

    impl crate::ResolvedObject<()> for MergedObject {
        fn type_name(&self) -> &'static str {
            "User"
        }

        fn resolve<'a>(
            &'a self,
            _context: &'a (),
            coordinate: FieldCoordinate<'a>,
            _arguments: &'a JsonMap,
        ) -> ::core::pin::Pin<
            Box<
                dyn ::core::future::Future<Output = Result<ResolvedValue, ResolverError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                match coordinate.field {
                    "name" => Ok(ResolvedValue::Json(json!(self.name))),
                    "id" => Ok(ResolvedValue::Json(json!(self.id))),
                    "friend" => {
                        self.friend_calls.fetch_add(1, Ordering::Relaxed);
                        Ok(ResolvedValue::Object(Box::new(Self {
                            name: "Friend",
                            id: "friend-id",
                            friend_calls: Arc::clone(&self.friend_calls),
                        })))
                    }
                    field => Err(ResolverError::new(format!("Unknown User field '{field}'"))),
                }
            })
        }
    }

    fn assert_send<T: Send>(_: &T) {}

    fn coerce_arguments(schema_source: &str, request: Request) -> JsonMap {
        let schema = Schema::parse_and_validate(schema_source, "schema.graphql").unwrap();
        let prepared = prepare_request(&schema, &request).unwrap();
        let field = super::collect_fields(&schema, &prepared)
            .into_values()
            .next()
            .unwrap()[0];

        super::coerce_argument_values(
            &schema,
            &prepared,
            &[],
            field,
            &field.definition,
            &mut super::InputBudget::new(&prepared.argument_work, usize::MAX),
        )
        .unwrap()
        .values
    }

    async fn execute_value(field_type: &str, value: JsonValue) -> JsonValue {
        let schema = Schema::parse_and_validate(
            format!("type Query {{ values: {field_type} }}"),
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { values }");
        let dispatcher = ValueDispatcher(value);

        to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap()
    }

    async fn execute_list_with_null_item(field_type: &str) -> JsonValue {
        execute_value(field_type, json!(["A", null, "B"])).await
    }

    #[tokio::test]
    async fn aliased_variable_arguments_execute_linearly() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = ValueDispatcher(json!("hi"));
        let options = super::ExecutionOptions {
            token_limit: usize::MAX,
            ..Default::default()
        };
        let mut elapsed = Vec::new();
        for count in [10_000, 30_000] {
            let definitions = (0..count)
                .map(|index| format!("$v{index}: String!"))
                .collect::<Vec<_>>()
                .join(" ");
            let fields = (0..count)
                .map(|index| format!("a{index}: hello(name: $v{})", count - 1 - index))
                .collect::<Vec<_>>()
                .join(" ");
            let variables = (0..count)
                .map(|index| (format!("v{index}").into(), JsonValue::from("name")))
                .collect::<JsonMap>();
            let request = Request::new(format!("query({definitions}) {{ {fields} }}"))
                .with_variables(variables);

            let start = std::time::Instant::now();
            let response =
                super::execute_with_options(&schema, &request, &dispatcher, &(), options).await;
            elapsed.push(start.elapsed());

            let response = to_value(response).unwrap();
            assert!(
                response.get("errors").is_none(),
                "{:?}",
                response.get("errors")
            );
            assert_eq!(response["data"].as_object().unwrap().len(), count);
        }
        let (small, large) = (elapsed[0], elapsed[1]);

        assert!(
            large < small * 5,
            "executing 3x more variable arguments took {large:?} versus {small:?}"
        );
    }

    #[tokio::test]
    async fn server_validation_work_multiplier_controls_request_validation() {
        let schema =
            Schema::parse_and_validate("type Query { immediate: Int! }", "schema.graphql").unwrap();
        let fields = (0..128)
            .map(|index| format!("f{index}: immediate"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut document = String::from("query Main { immediate }");
        for index in 0..32 {
            document.push_str(&format!(" query Extra{index} {{ ...Shared }}"));
        }
        document.push_str(&format!(" fragment Shared on Query {{ {fields} }}"));
        let request = Request::new(document).with_operation_name("Main");
        let dispatcher = ValueDispatcher(json!(0));

        let rejected = super::execute_with_options(
            &schema,
            &request,
            &dispatcher,
            &(),
            super::ExecutionOptions::default(),
        )
        .await;
        assert!(rejected.is_request_error());

        let accepted = super::execute_with_options(
            &schema,
            &request,
            &dispatcher,
            &(),
            super::ExecutionOptions {
                validation_work_multiplier: 64,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(
            to_value(accepted).unwrap(),
            json!({ "data": { "immediate": 0 } })
        );
    }

    #[test]
    fn direct_root_field_is_collected_by_response_key() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();

        let request = Request::new(
            r#"
                query {
                    greeting: hello(name: "Sheri")
                }
            "#,
        );

        let prepared = prepare_request(&schema, &request).unwrap();

        let fields = super::collect_fields(&schema, &prepared);
        let collected = fields.get("greeting").unwrap();

        assert_eq!(fields.len(), 1);
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].name.as_str(), "hello");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn field_inside_named_fragment_is_executed() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            r#"
                query {
                    ...Greeting
                }

                fragment Greeting on Query {
                    hello(name: "Sheri")
                }
            "#,
        );
        let context = TestContext { greeting: "Hello" };

        let response = super::execute(&schema, &request, &TestDispatcher, &context).await;

        assert_eq!(
            to_value(response).unwrap(),
            json!({
                "data": {
                    "hello": "Hello, Sheri"
                }
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_fields_are_executed_once() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new(
            r#"
                query {
                    hello
                    ...Greeting
                }

                fragment Greeting on Query {
                    hello
                }
            "#,
        );
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(
            to_value(response).unwrap(),
            json!({ "data": { "hello": "unexpected resolver call" } })
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_field_error_is_reported_once_with_all_locations() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String }", "schema.graphql").unwrap();
        let request = Request::new(
            "query {\n  greeting: hello\n  ...Again\n}\nfragment Again on Query {\n  greeting: hello\n}",
        );
        let dispatcher = CountingFailingDispatcher(AtomicUsize::new(0));

        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(response["data"], json!({ "greeting": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["greeting"]));
        assert_eq!(errors[0]["extensions"]["code"], "GREETING_FAILED");
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 13 },
                { "line": 6, "column": 13 },
            ])
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_field_completion_error_is_reported_once_with_all_locations() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String }", "schema.graphql").unwrap();
        let request = Request::new(
            "query {\n  greeting: hello\n  ...Again\n}\nfragment Again on Query {\n  greeting: hello\n}",
        );
        let dispatcher = ValueDispatcher(json!({ "unexpected": true }));

        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(response["data"], json!({ "greeting": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["greeting"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 13 },
                { "line": 6, "column": 13 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_non_null_completion_error_is_reported_once_with_all_locations() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new(
            "query {\n  greeting: hello\n  ...Again\n}\nfragment Again on Query {\n  greeting: hello\n}",
        );

        let response =
            to_value(super::execute(&schema, &request, &NullDispatcher, &()).await).unwrap();

        assert_eq!(response["data"], JsonValue::Null);
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["greeting"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 13 },
                { "line": 6, "column": 13 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_list_completion_error_is_reported_once_with_all_locations() {
        let schema =
            Schema::parse_and_validate("type Query { hello: [String] }", "schema.graphql").unwrap();
        let request = Request::new(
            "query {\n  greeting: hello\n  ...Again\n}\nfragment Again on Query {\n  greeting: hello\n}",
        );
        let dispatcher = ValueDispatcher(json!("not a list"));

        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(response["data"], json!({ "greeting": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["greeting"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 13 },
                { "line": 6, "column": 13 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_object_completion_error_is_reported_once_with_all_locations() {
        let schema = Schema::parse_and_validate(
            "type Query { hello: User } type User { name: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            "query {\n  greeting: hello { name }\n  ...Again\n}\nfragment Again on Query {\n  greeting: hello { name }\n}",
        );
        let dispatcher = ValueDispatcher(json!({ "name": "Sheri" }));

        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(response["data"], json!({ "greeting": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["greeting"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 13 },
                { "line": 6, "column": 13 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_invalid_runtime_type_error_is_reported_once_with_all_locations() {
        let schema = Schema::parse_and_validate(
            "union Search = User | Organization \
             type Query { search: Search } \
             type User { name: String! } \
             type Organization { name: String! } \
             type Post { name: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            "query {\n  result: search { __typename }\n  ...Again\n}\nfragment Again on Query {\n  result: search { __typename }\n}",
        );

        let response = to_value(
            super::execute(&schema, &request, &InvalidAbstractDispatcher("Post"), &()).await,
        )
        .unwrap();

        assert_eq!(response["data"], json!({ "result": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["result"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 11 },
                { "line": 6, "column": 11 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_unknown_runtime_type_error_is_reported_once_with_all_locations() {
        let schema = Schema::parse_and_validate(
            "type Query { viewer: User } type User { name: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            "query {\n  result: viewer { __typename }\n  ...Again\n}\nfragment Again on Query {\n  result: viewer { __typename }\n}",
        );

        let response = to_value(
            super::execute(&schema, &request, &InvalidAbstractDispatcher("Ghost"), &()).await,
        )
        .unwrap();

        assert_eq!(response["data"], json!({ "result": null }));
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["path"], json!(["result"]));
        assert_eq!(
            errors[0]["locations"],
            json!([
                { "line": 2, "column": 11 },
                { "line": 6, "column": 11 },
            ])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merged_object_fields_complete_every_subselection_once() {
        let schema = Schema::parse_and_validate(
            "type Query { viewer: User! } type User { name: String! id: ID! friend: User! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            r#"
                query {
                    viewer { name friend { name } }
                    viewer { id friend { id } }
                }
            "#,
        );
        let friend_calls = Arc::new(AtomicUsize::new(0));
        let dispatcher = MergedObjectDispatcher {
            viewer_calls: AtomicUsize::new(0),
            friend_calls: Arc::clone(&friend_calls),
        };

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(
            to_value(response).unwrap(),
            json!({
                "data": {
                    "viewer": {
                        "name": "Viewer",
                        "id": "viewer-id",
                        "friend": {
                            "name": "Friend",
                            "id": "friend-id",
                        },
                    },
                },
            })
        );
        assert_eq!(dispatcher.viewer_calls.load(Ordering::Relaxed), 1);
        assert_eq!(friend_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skipped_field_is_not_executed() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new("query { hello @skip(if: true) }");
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(to_value(response).unwrap(), json!({ "data": {} }));
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn fragment_include_directive_uses_coerced_variable() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let variables = json!({ "include": false }).as_object().unwrap().clone();
        let request = Request::new(
            r#"
                query Greeting($include: Boolean!) {
                    ...GreetingFields @include(if: $include)
                }

                fragment GreetingFields on Query {
                    hello
                }
            "#,
        )
        .with_variables(variables);
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(to_value(response).unwrap(), json!({ "data": {} }));
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_applicable_inline_fragment_is_not_executed() {
        let schema = Schema::parse_and_validate(
            r#"
                interface Node { id: ID! }
                type Query implements Node { id: ID! }
                type Other implements Node { id: ID!, secret: String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            r#"
                query {
                    ... on Node {
                        ... on Other {
                            secret
                        }
                    }
                }
            "#,
        );
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(to_value(response).unwrap(), json!({ "data": {} }));
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn literal_argument_is_coerced_for_resolver_dispatch() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();

        let request = Request::new(
            r#"
                query {
                    hello(name: "Sheri")
                }
            "#,
        );

        let prepared = prepare_request(&schema, &request).unwrap();
        let fields = super::collect_fields(&schema, &prepared);
        let field = fields.get("hello").unwrap()[0];

        let arguments = super::coerce_argument_values(
            &schema,
            &prepared,
            &[],
            field,
            &field.definition,
            &mut super::InputBudget::new(&prepared.argument_work, usize::MAX),
        )
        .unwrap();

        assert_eq!(arguments.values.get("name"), Some(&json!("Sheri")));
    }

    #[test]
    fn finite_defaults_can_be_reused_across_list_items_and_arguments() {
        let arguments = coerce_arguments(
            "input R { next: R = {next: null} } \
             type Query { hello(first: [R], second: R): String }",
            Request::new("{ hello(first: [{}, {}], second: {}) }"),
        );

        assert_eq!(
            JsonValue::Object(arguments),
            json!({
                "first": [{ "next": { "next": null } }, { "next": { "next": null } }],
                "second": { "next": { "next": null } }
            })
        );
    }

    #[test]
    fn coerced_variable_is_used_as_an_argument() {
        let variables = json!({ "name": "Sheri" }).as_object().unwrap().clone();
        let request = Request::new(
            r#"
                query Greeting($name: String!) {
                    hello(name: $name)
                }
            "#,
        )
        .with_variables(variables);

        let arguments = coerce_arguments("type Query { hello(name: String!): String! }", request);

        assert_eq!(arguments.get("name"), Some(&json!("Sheri")));
    }

    #[test]
    fn omitted_nullable_argument_is_absent_and_explicit_null_is_preserved() {
        let arguments = coerce_arguments(
            "type Query { hello(omitted: String, explicit: String): String! }",
            Request::new("query { hello(explicit: null) }"),
        );

        assert!(!arguments.contains_key("omitted"));
        assert_eq!(arguments.get("explicit"), Some(&json!(null)));
    }

    #[test]
    fn argument_default_is_used_when_the_argument_is_omitted() {
        let arguments = coerce_arguments(
            r#"type Query { hello(name: String! = "Sheri"): String! }"#,
            Request::new("query { hello }"),
        );

        assert_eq!(arguments.get("name"), Some(&json!("Sheri")));
    }

    #[test]
    fn input_object_defaults_and_single_value_list_coercion_are_applied() {
        let arguments = coerce_arguments(
            r#"
                input GreetingInput {
                    name: String!
                    titles: [String!]! = "Detective"
                }

                type Query {
                    hello(input: GreetingInput!): String!
                }
            "#,
            Request::new(r#"query { hello(input: { name: "Sheri" }) }"#),
        );

        assert_eq!(
            arguments.get("input"),
            Some(&json!({
                "name": "Sheri",
                "titles": ["Detective"]
            }))
        );
    }

    #[test]
    fn variable_inside_an_input_object_uses_its_coerced_value() {
        let variables = json!({ "name": "Sheri" }).as_object().unwrap().clone();
        let request = Request::new(
            r#"
                query Greeting($name: String!) {
                    hello(input: { name: $name })
                }
            "#,
        )
        .with_variables(variables);

        let arguments = coerce_arguments(
            r#"
                input GreetingInput { name: String! }
                type Query { hello(input: GreetingInput!): String! }
            "#,
            request,
        );

        assert_eq!(arguments.get("input"), Some(&json!({ "name": "Sheri" })));
    }

    #[test]
    fn argument_coercion_error_contains_alias_aware_path() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query {
                    hello(name: String! = "Sheri"): String!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();

        let variables = json!({ "name": null }).as_object().unwrap().clone();
        let request = Request::new(
            r#"
                query Greeting($name: String) {
                    greeting: hello(name: $name)
                }
            "#,
        )
        .with_variables(variables);

        let prepared = prepare_request(&schema, &request).unwrap();
        let field = super::collect_fields(&schema, &prepared)
            .get("greeting")
            .unwrap()[0];
        let path = vec![ResponseDataPathSegment::Field(field.response_key().clone())];

        let error = super::coerce_argument_values(
            &schema,
            &prepared,
            &path,
            field,
            &field.definition,
            &mut super::InputBudget::new(&prepared.argument_work, usize::MAX),
        )
        .unwrap_err();

        assert_eq!(error.path, path);
    }

    #[test]
    fn resolver_error_is_enriched_with_location_and_alias_aware_path() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String }", "schema.graphql").unwrap();
        let request = Request::new(
            r#"
                query {
                    greeting: hello
                }
            "#,
        );

        let prepared = prepare_request(&schema, &request).unwrap();
        let field = super::collect_fields(&schema, &prepared)
            .get("greeting")
            .unwrap()[0];
        let path = vec![ResponseDataPathSegment::Field(field.response_key().clone())];
        let resolver_error =
            ResolverError::new("Greeting failed.").with_extension("code", "GREETING_FAILED");

        let error =
            super::resolver_error_to_graphql_error(&prepared, &[field], &path, resolver_error);

        assert_eq!(error.message, "Greeting failed.");
        assert_eq!(
            error.extensions.get("code"),
            Some(&json!("GREETING_FAILED"))
        );
        assert!(!error.locations.is_empty());
        assert_eq!(error.path, path);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handwritten_dispatch_receives_coerced_arguments_and_borrowed_context() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(r#"query { hello(name: "Sheri") }"#);
        let greeting = String::from("Hello");
        let context = TestContext {
            greeting: &greeting,
        };
        let dispatcher = TestDispatcher;

        let future = super::execute(&schema, &request, &dispatcher, &context);

        assert_send(&future);

        let response = future.await;

        assert_eq!(
            to_value(response).unwrap(),
            json!({
                "data": {
                    "hello": "Hello, Sheri"
                }
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn overlapping_requests_keep_their_context_values() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(r#"query { hello(name: "Sheri") }"#);
        let first_context = TestContext { greeting: "Hello" };
        let second_context = TestContext {
            greeting: "Bonjour",
        };
        let dispatcher = TestDispatcher;

        let (first, second) = tokio::join!(
            super::execute(&schema, &request, &dispatcher, &first_context),
            super::execute(&schema, &request, &dispatcher, &second_context),
        );

        assert_eq!(
            to_value(first).unwrap(),
            json!({ "data": { "hello": "Hello, Sheri" } })
        );
        assert_eq!(
            to_value(second).unwrap(),
            json!({ "data": { "hello": "Bonjour, Sheri" } })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn execution_succeeds_after_a_domain_error() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new("query { hello }");
        let dispatcher = RecoveringDispatcher(AtomicUsize::new(0));

        let failed = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();
        let succeeded =
            to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(failed.get("data"), Some(&JsonValue::Null));
        assert!(
            failed
                .get("errors")
                .and_then(JsonValue::as_array)
                .is_some_and(|errors| !errors.is_empty())
        );
        assert_eq!(succeeded, json!({ "data": { "hello": "Hello" } }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn query_root_fields_make_progress_concurrently_and_preserve_response_order() {
        let schema = Schema::parse_and_validate(
            "type Query { first: String!, second: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { second first }");
        let dispatcher = ConcurrentDispatcher {
            barrier: Arc::new(Barrier::new(2)),
        };

        let response = tokio::time::timeout(
            Duration::from_secs(1),
            super::execute(&schema, &request, &dispatcher, &()),
        )
        .await
        .expect("independent query root fields must make progress concurrently");

        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"data":{"second":"second","first":"first"}}"#
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nested_fields_make_progress_concurrently_and_preserve_error_metadata() {
        let schema = Schema::parse_and_validate(
            "type Query { nested: Nested } type Nested { first: String!, second: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { nested { failed: first second } }");
        let dispatcher = ConcurrentDispatcher {
            barrier: Arc::new(Barrier::new(2)),
        };

        let response = tokio::time::timeout(
            Duration::from_secs(1),
            super::execute(&schema, &request, &dispatcher, &()),
        )
        .await
        .expect("independent nested fields must make progress concurrently");
        let response = to_value(response).unwrap();

        assert_eq!(response["data"]["nested"], JsonValue::Null);
        assert_eq!(response["errors"][0]["message"], "Nested field failed.");
        assert_eq!(response["errors"][0]["path"], json!(["nested", "failed"]));
        assert_eq!(response["errors"][0]["extensions"]["code"], "NESTED_FAILED");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn list_items_make_progress_concurrently_and_preserve_ordered_errors() {
        let schema = Schema::parse_and_validate(
            "type Query { items: [Item!]! } type Item { value: Int }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { results: items { value } }");
        let dispatcher = ConcurrentDispatcher {
            barrier: Arc::new(Barrier::new(3)),
        };

        let response = tokio::time::timeout(
            Duration::from_secs(1),
            super::execute(&schema, &request, &dispatcher, &()),
        )
        .await
        .expect("independent list items must make progress concurrently");
        let response = to_value(response).unwrap();

        assert_eq!(
            response["data"]["results"],
            json!([{ "value": null }, { "value": 1 }, { "value": null }])
        );
        assert_eq!(response["errors"].as_array().unwrap().len(), 2);
        assert_eq!(
            response["errors"][0]["path"],
            json!(["results", 0, "value"])
        );
        assert_eq!(response["errors"][0]["extensions"]["code"], "ITEM_FAILED");
        assert_eq!(
            response["errors"][1]["path"],
            json!(["results", 2, "value"])
        );
        assert_eq!(response["errors"][1]["extensions"]["code"], "ITEM_FAILED");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nested_mutation_fields_use_normal_concurrent_execution() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query { noop: Boolean }
                type Mutation { update: Nested! }
                type Nested { first: String!, second: String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("mutation { update { second first } }");
        let dispatcher = ConcurrentDispatcher {
            barrier: Arc::new(Barrier::new(2)),
        };

        let response = tokio::time::timeout(
            Duration::from_secs(1),
            super::execute(&schema, &request, &dispatcher, &()),
        )
        .await
        .expect("nested mutation fields must use normal concurrent execution");

        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"data":{"update":{"second":"second","first":"first"}}}"#
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropping_request_future_drops_all_started_field_futures() {
        let schema = Schema::parse_and_validate(
            "type Query { first: String, second: String }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { first second }");
        let dispatcher = PendingDispatcher {
            started: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
        };
        let mut execution = Box::pin(super::execute(&schema, &request, &dispatcher, &()));

        poll_fn(|context| {
            assert!(execution.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(execution);

        assert_eq!(dispatcher.started.load(Ordering::Relaxed), 2);
        assert_eq!(dispatcher.dropped.load(Ordering::Relaxed), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mutation_root_fields_execute_in_document_order() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query { noop: String }
                type Mutation { first: String!, second: String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        // Document order differs from schema order.
        let request = Request::new("mutation { second first }");
        let dispatcher = OrderingDispatcher(Mutex::new(Vec::new()));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"data":{"second":"second","first":"first"}}"#
        );
        assert_eq!(
            *dispatcher.0.lock().unwrap(),
            ["start second", "end second", "start first", "end first"]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn variable_input_reaches_dispatcher_and_produces_greeting() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let variables = json!({ "name": "Sheri" }).as_object().unwrap().clone();
        let request = Request::new(
            r#"
                query Greeting($name: String!) {
                    hello(name: $name)
                }
            "#,
        )
        .with_variables(variables);
        let greeting = String::from("Hello");
        let context = TestContext {
            greeting: &greeting,
        };

        let response = super::execute(&schema, &request, &TestDispatcher, &context).await;

        assert_eq!(
            to_value(response).unwrap(),
            json!({
                "data": {
                    "hello": "Hello, Sheri"
                }
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn invalid_variable_inputs_do_not_invoke_dispatcher() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let cases = [
            ("missing", JsonMap::new()),
            ("null", json!({ "name": null }).as_object().unwrap().clone()),
            (
                "incompatible",
                json!({ "name": 42 }).as_object().unwrap().clone(),
            ),
        ];
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        for (case, variables) in cases {
            let request = Request::new(
                r#"
                    query Greeting($name: String!) {
                        hello(name: $name)
                    }
                "#,
            )
            .with_variables(variables);

            let response = super::execute(&schema, &request, &dispatcher, &()).await;
            let response = to_value(response).unwrap();

            assert!(response.get("data").is_none(), "{case}");
            assert!(
                response
                    .get("errors")
                    .and_then(JsonValue::as_array)
                    .is_some_and(|errors| !errors.is_empty()),
                "{case}"
            );
            assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0, "{case}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nested_custom_scalar_variables_are_validated_before_dispatch() {
        struct ScalarVariableDispatcher {
            resolver_calls: AtomicUsize,
            values: Mutex<Vec<JsonValue>>,
        }

        impl super::Dispatcher<()> for ScalarVariableDispatcher {
            fn validate_custom_scalar_variable(
                &self,
                scalar_name: &str,
                value: &JsonValue,
            ) -> Result<(), ResolverError> {
                assert_eq!(scalar_name, "Token");
                self.values.lock().unwrap().push(value.clone());
                if value == "bad" {
                    Err(ResolverError::new("invalid token").with_extension("code", "INVALID_TOKEN"))
                } else {
                    Ok(())
                }
            }

            async fn resolve<'a>(
                &'a self,
                _context: &'a (),
                _coordinate: FieldCoordinate<'a>,
                _arguments: &'a JsonMap,
            ) -> Result<ResolvedValue, ResolverError> {
                self.resolver_calls.fetch_add(1, Ordering::Relaxed);
                Ok(ResolvedValue::Json(json!("accepted")))
            }
        }

        let schema = Schema::parse_and_validate(
            r#"
                scalar Token
                input Payload { values: [Token!]! }
                type Query { inspect(payload: Payload!): String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let variables = json!({
            "payload": { "values": ["ok", "bad"] },
        })
        .as_object()
        .unwrap()
        .clone();
        let request = Request::new("query($payload: Payload!) { inspect(payload: $payload) }")
            .with_variables(variables);
        let dispatcher = ScalarVariableDispatcher {
            resolver_calls: AtomicUsize::new(0),
            values: Mutex::new(Vec::new()),
        };

        let response = super::execute(&schema, &request, &dispatcher, &()).await;
        let response = to_value(response).unwrap();

        assert!(response.get("data").is_none());
        assert_eq!(response["errors"][0]["message"], "invalid token");
        assert_eq!(response["errors"][0]["extensions"]["code"], "INVALID_TOKEN");
        assert!(response["errors"][0].get("path").is_none());
        assert_eq!(dispatcher.resolver_calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            *dispatcher.values.lock().unwrap(),
            [json!("ok"), json!("bad")]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resolver_error_on_non_null_root_field_propagates_null_to_data() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new("query { hello }");

        let response = super::execute(&schema, &request, &FailingDispatcher, &()).await;
        let response = to_value(response).unwrap();

        assert_eq!(response.get("data"), Some(&JsonValue::Null));
        assert_eq!(response["errors"][0]["message"], "Greeting failed.");
        assert_eq!(response["errors"][0]["path"], json!(["hello"]));
        assert_eq!(
            response["errors"][0]["extensions"]["code"],
            "GREETING_FAILED"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_null_field_returning_null_adds_field_error() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let request = Request::new("query { hello }");

        let response = super::execute(&schema, &request, &NullDispatcher, &()).await;
        let response = to_value(response).unwrap();

        assert_eq!(response.get("data"), Some(&JsonValue::Null));

        let errors = response
            .get("errors")
            .and_then(JsonValue::as_array)
            .expect("a non-null field returning null must produce an error");

        assert_eq!(errors.len(), 1);
        assert!(
            errors[0]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(errors[0]["path"], json!(["hello"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nullable_list_preserves_null_items() {
        let response = execute_list_with_null_item("[String]").await;

        assert_eq!(
            response,
            json!({
                "data": {
                    "values": ["A", null, "B"]
                }
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_null_list_preserves_nullable_items() {
        let response = execute_list_with_null_item("[String]!").await;

        assert_eq!(
            response,
            json!({
                "data": {
                    "values": ["A", null, "B"]
                }
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn null_non_null_item_nullifies_nullable_list() {
        let response = execute_list_with_null_item("[String!]").await;

        assert_eq!(response["data"]["values"], JsonValue::Null);
        assert_eq!(response["errors"][0]["path"], json!(["values", 1]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn null_non_null_item_propagates_through_non_null_list() {
        let response = execute_list_with_null_item("[String!]!").await;

        assert_eq!(response["data"], JsonValue::Null);
        assert_eq!(response["errors"][0]["path"], json!(["values", 1]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nullable_list_returning_non_list_becomes_null_with_execution_error() {
        let response = execute_value("[String]", json!("not a list")).await;

        assert_eq!(response["data"]["values"], JsonValue::Null);
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(response["errors"][0]["path"], json!(["values"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn non_null_list_returning_non_list_propagates_null_to_root() {
        let response = execute_value("[String]!", json!("not a list")).await;

        assert_eq!(response["data"], JsonValue::Null);
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(response["errors"][0]["path"], json!(["values"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn string_field_returning_incompatible_value_becomes_execution_error() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String }", "schema.graphql").unwrap();
        let request = Request::new("query { hello }");
        let dispatcher = ValueDispatcher(json!({ "unexpected": true }));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;
        let response = to_value(response).unwrap();

        assert_eq!(response["data"]["hello"], JsonValue::Null);
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(response["errors"][0]["path"], json!(["hello"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_accepts_int_results_at_boundaries() {
        for value in [i32::MIN, 0, i32::MAX] {
            let response = execute_value("Int!", json!(value)).await;

            assert_eq!(response, json!({ "data": { "values": value } }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_accepts_finite_float_results() {
        for value in [0.0, -0.0, 1.5, -2.5, f64::MIN, f64::MAX] {
            let response = execute_value("Float!", json!(value)).await;

            assert_eq!(response, json!({ "data": { "values": value } }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_accepts_boolean_results() {
        for value in [false, true] {
            let response = execute_value("Boolean!", json!(value)).await;

            assert_eq!(response, json!({ "data": { "values": value } }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_preserves_id_string_results() {
        for value in ["001", "", "Sheri"] {
            let response = execute_value("ID!", json!(value)).await;

            assert_eq!(response, json!({ "data": { "values": value } }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_accepts_enum_members_and_rejects_unknown_results() {
        for field_type in ["Status", "Status!"] {
            let schema = Schema::parse_and_validate(
                format!("enum Status {{ OPEN CLOSED }} type Query {{ values: {field_type} }}"),
                "schema.graphql",
            )
            .unwrap();
            let request = Request::new("{ values }");

            for value in [json!("OPEN"), json!("CLOSED"), json!("UNKNOWN"), json!(42)] {
                let valid = value == json!("OPEN") || value == json!("CLOSED");
                let response = to_value(
                    super::execute(&schema, &request, &ValueDispatcher(value.clone()), &()).await,
                )
                .unwrap();

                if valid {
                    assert_eq!(response, json!({ "data": { "values": value } }));
                } else {
                    let expected_data = if field_type == "Status!" {
                        JsonValue::Null
                    } else {
                        json!({ "values": null })
                    };
                    assert_eq!(response["data"], expected_data);
                    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                    assert_eq!(response["errors"][0]["path"], json!(["values"]));
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_rejects_invalid_scalar_results() {
        for (name, value) in [
            ("Int", json!(i64::from(i32::MIN) - 1)),
            ("Int", json!(i64::from(i32::MAX) + 1)),
            ("Int", json!({ "invalid": true })),
            ("Float", json!({ "invalid": true })),
            ("Boolean", json!({ "invalid": true })),
            ("ID", json!({ "invalid": true })),
        ] {
            for non_null in [false, true] {
                let field_type = format!("{name}{}", if non_null { "!" } else { "" });
                let response = execute_value(&field_type, value.clone()).await;
                let expected_data = if non_null {
                    JsonValue::Null
                } else {
                    json!({ "values": null })
                };

                assert_eq!(response["data"], expected_data, "{field_type}: {value}");
                assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                assert_eq!(response["errors"][0]["path"], json!(["values"]));
                assert!(
                    response["errors"][0]["message"]
                        .as_str()
                        .is_some_and(|message| !message.is_empty())
                );
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaf_completion_invalid_int_item_follows_list_nullability() {
        for (field_type, expected_data) in [
            ("[Int]", json!({ "values": [1, null, 2] })),
            ("[Int]!", json!({ "values": [1, null, 2] })),
            ("[Int!]", json!({ "values": null })),
            ("[Int!]!", JsonValue::Null),
        ] {
            let response = execute_value(field_type, json!([1, i64::from(i32::MAX) + 1, 2])).await;

            assert_eq!(response["data"], expected_data, "{field_type}");
            assert_eq!(response["errors"].as_array().unwrap().len(), 1);
            assert_eq!(response["errors"][0]["path"], json!(["values", 1]));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn embedded_conversion_errors_follow_list_nullability_and_preserve_extensions() {
        struct ConversionErrorDispatcher;

        impl super::Dispatcher<()> for ConversionErrorDispatcher {
            async fn resolve<'a>(
                &'a self,
                _: &'a (),
                _: FieldCoordinate<'a>,
                _: &'a JsonMap,
            ) -> Result<ResolvedValue, ResolverError> {
                Ok(ResolvedValue::List(vec![
                    ResolvedValue::Json(json!(1.5)),
                    ResolvedValue::Error(
                        ResolverError::new("Invalid Float result.")
                            .with_extension("code", "INVALID_FLOAT"),
                    ),
                    ResolvedValue::Json(json!(2.5)),
                ]))
            }
        }

        for (field_type, expected_data) in [
            ("[Float]", json!({ "numbers": [1.5, null, 2.5] })),
            ("[Float]!", json!({ "numbers": [1.5, null, 2.5] })),
            ("[Float!]", json!({ "numbers": null })),
            ("[Float!]!", JsonValue::Null),
        ] {
            let schema = Schema::parse_and_validate(
                format!("type Query {{ values: {field_type} }}"),
                "schema.graphql",
            )
            .unwrap();
            let request = Request::new("{ numbers: values }");
            let response =
                to_value(super::execute(&schema, &request, &ConversionErrorDispatcher, &()).await)
                    .unwrap();

            assert_eq!(response["data"], expected_data, "{field_type}");
            assert_eq!(response["errors"].as_array().unwrap().len(), 1);
            assert_eq!(response["errors"][0]["path"], json!(["numbers", 1]));
            assert_eq!(response["errors"][0]["message"], "Invalid Float result.");
            assert_eq!(response["errors"][0]["extensions"]["code"], "INVALID_FLOAT");
            assert_eq!(
                response["errors"][0]["locations"],
                json!([{ "line": 1, "column": 12 }])
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsupported_object_result_becomes_execution_error() {
        let schema = Schema::parse_and_validate(
            "type Query { viewer: User } type User { name: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("query { viewer { name } }");
        let dispatcher = ValueDispatcher(json!({ "name": "Sheri" }));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;
        let response = to_value(response).unwrap();

        assert_eq!(response["data"]["viewer"], JsonValue::Null);
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(response["errors"][0]["path"], json!(["viewer"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn invalid_abstract_runtime_type_becomes_one_execution_error() {
        let schema = Schema::parse_and_validate(
            "union Search = User | Organization \
             type Query { search: Search } \
             type User { name: String! } \
             type Organization { name: String! } \
             type Post { name: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("{ result: search { __typename } }");

        let response = to_value(
            super::execute(&schema, &request, &InvalidAbstractDispatcher("Post"), &()).await,
        )
        .unwrap();

        assert_eq!(response["data"], json!({ "result": null }));
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(
            response["errors"][0]["message"],
            "Runtime Object type 'Post' is not valid for 'Search'."
        );
        assert_eq!(response["errors"][0]["path"], json!(["result"]));
        assert_eq!(
            response["errors"][0]["locations"],
            json!([{ "line": 1, "column": 11 }])
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn interface_selection_uses_object_field_nullability() {
        let schema = Schema::parse_and_validate(
            "interface Root { hello: String } \
             type Query implements Root { hello: String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("{ ... on Root { greeting: hello } }");

        let response =
            to_value(super::execute(&schema, &request, &NullDispatcher, &()).await).unwrap();

        assert_eq!(response["data"], JsonValue::Null);
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(response["errors"][0]["path"], json!(["greeting"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn interface_selection_uses_object_argument_default() {
        let schema = Schema::parse_and_validate(
            r#"
                interface Root { hello(name: String! = "Interface"): String! }
                type Query implements Root { hello(name: String! = "Sheri"): String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("{ ... on Root { hello } }");
        let context = TestContext { greeting: "Hello" };

        let response =
            to_value(super::execute(&schema, &request, &TestDispatcher, &context).await).unwrap();

        assert_eq!(response, json!({ "data": { "hello": "Hello, Sheri" } }));
    }

    #[test]
    fn variable_list_default_is_coerced_to_a_list() {
        let arguments = coerce_arguments(
            "type Query { hello(names: [String!]): String }",
            Request::new(r#"query($names: [String!] = "Sheri") { hello(names: $names) }"#),
        );

        assert_eq!(arguments.get("names"), Some(&json!(["Sheri"])));
    }

    #[test]
    fn variable_object_default_applies_input_field_defaults() {
        let arguments = coerce_arguments(
            r#"
                input GreetingInput { name: String! = "Sheri" }
                type Query { hello(input: GreetingInput): String }
            "#,
            Request::new("query($input: GreetingInput = {}) { hello(input: $input) }"),
        );

        assert_eq!(arguments.get("input"), Some(&json!({ "name": "Sheri" })));
    }

    #[test]
    fn nested_list_default_is_coerced_to_a_list() {
        let arguments = coerce_arguments(
            r#"
                input GreetingInput { names: [String!] = "Sheri" }
                type Query { hello(input: GreetingInput): String }
            "#,
            Request::new("query($input: GreetingInput = {}) { hello(input: $input) }"),
        );

        assert_eq!(arguments.get("input"), Some(&json!({ "names": ["Sheri"] })));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatch_identifies_root_fields_by_schema_coordinate() {
        struct RecordingDispatcher(Mutex<Vec<String>>);

        impl super::Dispatcher<()> for RecordingDispatcher {
            async fn resolve<'a>(
                &'a self,
                _context: &'a (),
                coordinate: FieldCoordinate<'a>,
                _arguments: &'a JsonMap,
            ) -> Result<ResolvedValue, ResolverError> {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{}.{}", coordinate.parent_type, coordinate.field));
                Ok(ResolvedValue::Json(json!("Hello")))
            }
        }

        let schema = Schema::parse_and_validate(
            "type Query { hello: String! } type Mutation { hello: String! }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = RecordingDispatcher(Mutex::new(Vec::new()));

        for document in ["query { hello }", "mutation { hello }"] {
            let response =
                to_value(super::execute(&schema, &Request::new(document), &dispatcher, &()).await)
                    .unwrap();
            assert_eq!(response, json!({ "data": { "hello": "Hello" } }));
        }

        let calls = dispatcher.0.lock().unwrap();
        assert_eq!(
            calls.as_slice(),
            ["Query.hello".to_owned(), "Mutation.hello".to_owned()]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn typename_returns_root_type_without_invoking_dispatcher() {
        let schema = Schema::parse_and_validate(
            "schema { query: ReadRoot mutation: WriteRoot } \
             type ReadRoot { hello: String } type WriteRoot { hello: String }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        for (document, expected) in [
            ("query { kind: __typename }", "ReadRoot"),
            ("mutation { kind: __typename }", "WriteRoot"),
        ] {
            let response =
                to_value(super::execute(&schema, &Request::new(document), &dispatcher, &()).await)
                    .unwrap();

            assert_eq!(response, json!({ "data": { "kind": expected } }));
            assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn introspection_exposes_the_generated_schema_without_dispatch() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new(
            "{ __schema { queryType { name } types { kind name fields { name args { name type { kind name ofType { kind name } } } type { kind name ofType { kind name } } } } } }",
        );
        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert!(response.get("errors").is_none(), "{response:?}");
        assert_eq!(response["data"]["__schema"]["queryType"]["name"], "Query");
        let types = response["data"]["__schema"]["types"].as_array().unwrap();
        let query = types.iter().find(|ty| ty["name"] == "Query").unwrap();
        assert_eq!(query["kind"], "OBJECT");
        let hello = query["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == "hello")
            .unwrap();
        assert_eq!(
            hello["type"],
            json!({ "kind": "NON_NULL", "name": null, "ofType": { "kind": "SCALAR", "name": "String" } })
        );
        assert_eq!(hello["args"][0]["name"], "name");
        assert_eq!(hello["args"][0]["type"], hello["type"]);
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn introspection_exposes_custom_scalar_specified_by_url() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar DateTime @specifiedBy(url: "https://example.com/date-time")
                type Query { now: DateTime }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new(r#"{ __type(name: "DateTime") { kind name specifiedByURL } }"#);
        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(
            response,
            json!({
                "data": {
                    "__type": {
                        "kind": "SCALAR",
                        "name": "DateTime",
                        "specifiedByURL": "https://example.com/date-time",
                    }
                }
            }),
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn type_lookup_honors_aliases_fragments_and_unknown_names() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new(
            "query($name: String!) { known: __type(name: $name) { ...TypeName } missing: __type(name: \"Missing\") { name } } fragment TypeName on __Type { name kind }",
        ).with_variables(json!({ "name": "Query" }).as_object().unwrap().clone());
        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(
            response,
            json!({ "data": { "known": { "name": "Query", "kind": "OBJECT" }, "missing": null } })
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disabled_introspection_rejects_schema_queries_before_dispatch() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new("{ __schema { queryType { name } } hello }");
        let response = to_value(
            super::execute_with_options(
                &schema,
                &request,
                &dispatcher,
                &(),
                super::ExecutionOptions {
                    introspection: false,
                    ..Default::default()
                },
            )
            .await,
        )
        .unwrap();

        assert!(response.get("data").is_none());
        assert_eq!(
            response["errors"][0]["locations"][0],
            json!({ "line": 1, "column": 3 })
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);

        let typename = to_value(
            super::execute_with_options(
                &schema,
                &Request::new("{ __typename }"),
                &dispatcher,
                &(),
                super::ExecutionOptions {
                    introspection: false,
                    ..Default::default()
                },
            )
            .await,
        )
        .unwrap();
        assert_eq!(typename, json!({ "data": { "__typename": "Query" } }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn introspection_list_depth_limit_applies_to_reused_fragments() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new(
            "{
              shallow: __type(name: \"Query\") { ...OneList }
              deep: __type(name: \"Query\") { fields { type { fields { type { ...OneList } } } } }
              hello
            }
            fragment OneList on __Type { fields { name } }",
        );

        let rejected = to_value(
            super::execute_with_options(
                &schema,
                &request,
                &dispatcher,
                &(),
                super::ExecutionOptions::default(),
            )
            .await,
        )
        .unwrap();
        assert!(rejected.get("data").is_none());
        assert_eq!(
            rejected["errors"][0]["message"],
            json!("Maximum introspection depth exceeded")
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);

        let accepted = to_value(
            super::execute_with_options(
                &schema,
                &request,
                &dispatcher,
                &(),
                super::ExecutionOptions {
                    introspection_list_depth_limit: 3,
                    ..Default::default()
                },
            )
            .await,
        )
        .unwrap();
        assert!(accepted.get("errors").is_none(), "{accepted}");
        assert_eq!(
            accepted["data"]["shallow"]["fields"][0]["name"],
            json!("hello")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn introspection_and_resolver_fields_share_one_response() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new("{ hello schema: __schema { queryType { name } } }");
        let response = to_value(super::execute(&schema, &request, &dispatcher, &()).await).unwrap();

        assert_eq!(
            response,
            json!({ "data": { "hello": "unexpected resolver call", "schema": { "queryType": { "name": "Query" } } } })
        );
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn schema_query_returns_nested_type_metadata() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(
            r#"
            query IntrospectionQuery {
              __schema {
                queryType { name }
                mutationType { name }
                types { ...FullType }
                directives { name locations args { name type { ...TypeRef } } }
              }
            }
            fragment FullType on __Type {
              kind name description
              fields(includeDeprecated: true) {
                name args { name type { ...TypeRef } }
                type { ...TypeRef }
              }
              inputFields { name type { ...TypeRef } }
              enumValues(includeDeprecated: true) { name }
              interfaces { name }
              possibleTypes { name }
            }
            fragment TypeRef on __Type {
              kind name ofType { kind name ofType { kind name } }
            }
            "#,
        );
        let response =
            to_value(super::execute(&schema, &request, &NullDispatcher, &()).await).unwrap();

        assert!(response.get("errors").is_none(), "{response:?}");
        assert_eq!(response["data"]["__schema"]["queryType"]["name"], "Query");
        assert_eq!(
            response["data"]["__schema"]["mutationType"],
            JsonValue::Null
        );
        assert!(
            response["data"]["__schema"]["directives"]
                .as_array()
                .is_some_and(|directives| !directives.is_empty())
        );
        let query = response["data"]["__schema"]["types"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ty| ty["name"] == "Query")
            .unwrap();
        let hello = &query["fields"][0];
        assert_eq!(hello["name"], "hello");
        assert_eq!(hello["args"][0]["name"], "name");
        assert_eq!(hello["type"]["kind"], "NON_NULL");
        assert_eq!(hello["type"]["ofType"]["name"], "String");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn single_response_execution_rejects_subscriptions_before_dispatch() {
        let schema = Schema::parse_and_validate(
            "type Query { hello: String } type Subscription { hello: String }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new("subscription { hello }");
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));

        let response = super::execute(&schema, &request, &dispatcher, &()).await;

        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
        assert!(response.requires_response_stream());
        let response = to_value(response).unwrap();
        assert!(response.get("data").is_none());
        assert!(
            response["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
        );

        let invalid = super::execute(
            &schema,
            &Request::new("subscription { missing }"),
            &dispatcher,
            &(),
        )
        .await;
        assert!(!invalid.requires_response_stream());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn introspection_errors_propagate_through_non_null_introspection_fields() {
        let schema =
            Schema::parse_and_validate("type Query { a: String b: String }", "schema.graphql")
                .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let (schema, dispatcher) = (&schema, &dispatcher);
        let run = move |document: &'static str, variables: JsonValue| async move {
            let request =
                Request::new(document).with_variables(variables.as_object().unwrap().clone());
            to_value(super::execute(schema, &request, dispatcher, &()).await).unwrap()
        };
        let schema_document =
            "query($d: Boolean) { a __schema { directives(includeDeprecated: $d) { name } } }";

        // `directives` and `__schema` are non-null, so the error nulls the whole response.
        let response = run(schema_document, json!({ "d": null })).await;
        assert_eq!(response["data"], JsonValue::Null, "{response}");
        assert!(response.get("data").is_some(), "{response}");
        assert_eq!(
            response["errors"].as_array().unwrap().len(),
            1,
            "{response}"
        );
        assert_eq!(
            response["errors"][0]["path"],
            json!(["__schema", "directives"])
        );

        let response = run(schema_document, json!({ "d": false })).await;
        assert!(response.get("errors").is_none(), "{response}");
        assert!(response["data"]["a"].is_string(), "{response}");
        assert!(
            response["data"]["__schema"]["directives"].is_array(),
            "{response}"
        );

        // `fields` is nullable, so the same error stops there.
        let response = run(
            "query($d: Boolean) { a __type(name: \"Query\") { fields(includeDeprecated: $d) { name } } }",
            json!({ "d": null }),
        )
        .await;
        assert!(response["data"]["a"].is_string(), "{response}");
        assert_eq!(
            response["data"]["__type"],
            json!({ "fields": null }),
            "{response}"
        );
        assert_eq!(response["errors"][0]["path"], json!(["__type", "fields"]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn requests_that_disallow_mutations_reject_them_after_validation() {
        let schema = Schema::parse_and_validate(
            "type Query { hello: String } type Mutation { hello(name: String!): String }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let (schema, dispatcher) = (&schema, &dispatcher);
        let execute = move |request: Request| async move {
            super::execute(schema, &request, dispatcher, &()).await
        };

        // The selected operation is checked after validation and before variable
        // coercion, so a missing required variable still reports the mutation.
        for request in [
            Request::new("mutation { hello(name: \"a\") }"),
            Request::new("mutation($name: String!) { hello(name: $name) }"),
            Request::new("query Q { hello } mutation M { hello(name: \"a\") }")
                .with_operation_name("M"),
        ] {
            let response = execute(request.with_mutations_allowed(false)).await;
            assert!(response.is_mutation_not_allowed());
            assert!(response.is_request_error());
            assert!(!response.is_syntax_error());
            let response = to_value(response).unwrap();
            assert!(response.get("data").is_none());
            assert!(
                response["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty())
            );
        }
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);

        // Syntax and validation errors keep their own classification.
        let syntax = execute(Request::new("mutation {").with_mutations_allowed(false)).await;
        assert!(syntax.is_syntax_error());
        assert!(!syntax.is_mutation_not_allowed());
        let invalid =
            execute(Request::new("mutation { missing }").with_mutations_allowed(false)).await;
        assert!(invalid.is_request_error());
        assert!(!invalid.is_mutation_not_allowed());
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);

        // Queries still run, and requests allow mutations by default.
        let query = execute(
            Request::new("query Q { hello } mutation M { hello(name: \"a\") }")
                .with_operation_name("Q")
                .with_mutations_allowed(false),
        )
        .await;
        assert!(!query.is_request_error());
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 1);
        let mutation = execute(Request::new("mutation { hello(name: \"a\") }")).await;
        assert!(!mutation.is_request_error());
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disallowed_mutations_over_the_token_limit_are_syntax_errors() {
        let schema = Schema::parse_and_validate(
            "type Query { hello: String } type Mutation { hello(name: String!): String }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new("mutation { hello(name: \"a\") }").with_mutations_allowed(false);
        let options = super::ExecutionOptions {
            token_limit: 4,
            ..super::ExecutionOptions::default()
        };

        let response =
            super::execute_with_options(&schema, &request, &dispatcher, &(), options).await;

        assert!(response.is_syntax_error());
        assert!(!response.is_mutation_not_allowed());
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn subscribe_rejects_disallowed_mutations_before_dispatch() {
        let schema = Schema::parse_and_validate(
            "type Query { hello: String } type Mutation { hello(name: String!): String } type Subscription { hello: String }",
            "schema.graphql",
        )
        .unwrap();
        let dispatcher = CountingDispatcher(AtomicUsize::new(0));
        let request = Request::new("mutation { hello(name: \"a\") }").with_mutations_allowed(false);

        let Err(response) = super::subscribe(&schema, &request, &dispatcher, &()).await else {
            panic!("a disallowed mutation must not create a response stream");
        };

        assert!(response.is_mutation_not_allowed());
        assert_eq!(dispatcher.0.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn default_token_limit_bounds_syntax_errors() {
        let schema =
            Schema::parse_and_validate("type Query { immediate: Int! }", "schema.graphql").unwrap();
        let dispatcher = ValueDispatcher(json!(0));

        for unit in ["?", "}", "a "] {
            let request = Request::new(unit.repeat(100_000));

            let response = super::execute_with_options(
                &schema,
                &request,
                &dispatcher,
                &(),
                super::ExecutionOptions::default(),
            )
            .await;

            assert!(
                response.is_syntax_error(),
                "{unit:?}: expected a syntax error"
            );

            let body = to_value(response).unwrap();
            let errors = body["errors"].as_array().unwrap();
            assert!(
                errors.len() <= super::ExecutionOptions::default().request_error_limit,
                "{unit:?}: {} errors",
                errors.len()
            );
            assert!(
                errors.iter().any(|error| error["message"]
                    .as_str()
                    .unwrap()
                    .contains("token limit reached")),
                "{unit:?}: missing token limit error"
            );
        }
    }

    #[tokio::test]
    async fn server_token_limit_controls_request_parsing() {
        let schema =
            Schema::parse_and_validate("type Query { immediate: Int! }", "schema.graphql").unwrap();
        let request = Request::new(format!("{{ immediate {} }}", ",".repeat(20_000)));
        let dispatcher = ValueDispatcher(json!(0));

        let rejected = super::execute_with_options(
            &schema,
            &request,
            &dispatcher,
            &(),
            super::ExecutionOptions::default(),
        )
        .await;
        assert!(rejected.is_syntax_error());

        let accepted = super::execute_with_options(
            &schema,
            &request,
            &dispatcher,
            &(),
            super::ExecutionOptions {
                token_limit: 30_000,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(
            to_value(accepted).unwrap(),
            json!({ "data": { "immediate": 0 } })
        );
    }

    #[tokio::test]
    async fn request_error_limit_bounds_validation_errors() {
        let schema = Schema::parse_and_validate(
            "type Query { me: User } type User { friend: User name: String }",
            "schema.graphql",
        )
        .unwrap();
        let request = Request::new(format!(
            "{{ me {{ friend {{ {} }} }} }}",
            "x ".repeat(5_000)
        ));
        let dispatcher = ValueDispatcher(json!(null));

        for (options, expected) in [
            (super::ExecutionOptions::default(), 100),
            (
                super::ExecutionOptions {
                    request_error_limit: 5,
                    ..Default::default()
                },
                5,
            ),
        ] {
            let response =
                super::execute_with_options(&schema, &request, &dispatcher, &(), options).await;
            assert!(!response.is_syntax_error());

            let body = to_value(response).unwrap();
            assert!(body.get("data").is_none());
            let errors = body["errors"].as_array().unwrap();
            assert_eq!(errors.len(), expected);
            assert_eq!(
                errors.last().unwrap()["message"],
                "too many errors; additional errors were omitted"
            );
        }
    }
}
