//! GraphQL [requests](https://spec.graphql.org/draft/#request)
//!
//! This exists primarily to support [`introspection::partial_execute`].

use crate::executable::Operation;
#[cfg(doc)]
use crate::introspection;
use crate::parser::SourceMap;
use crate::parser::SourceSpan;
use crate::resolvers::input_coercion::InputCoercionError;
use crate::response::GraphQLError;
use crate::response::JsonMap;
use crate::validation::SuspectedValidationBug;
use crate::validation::Valid;
use crate::Schema;

/// Coerce the values of [variables](https://spec.graphql.org/draft/#sec-Language.Variables)
/// from a GraphQL request to the types expected by the operation.
///
/// This is [_CoerceVariableValues()_](https://spec.graphql.org/October2021/#CoerceVariableValues())
/// in the GraphQL specification.
///
/// Returns a [request error](https://spec.graphql.org/draft/#sec-Errors.Request-Errors)
/// if a value as an incompatible type, or if a required variable is not provided.
///
/// Applies the default [`VariableCoercionLimits`]; see
/// [`coerce_variable_values_with_limits`].
pub fn coerce_variable_values(
    schema: &Valid<Schema>,
    operation: &Operation,
    values: &JsonMap,
) -> Result<Valid<JsonMap>, RequestError> {
    coerce_variable_values_with_limits(schema, operation, values, VariableCoercionLimits::default())
}

/// Default for [`VariableCoercionLimits::depth_limit`].
///
/// Matches the default recursion limit of `serde_json`, so a value parsed from a JSON
/// request body with that limit never fails the check of the provided value. The value
/// can still exceed the limit once input object defaults are filled in.
pub const DEFAULT_VARIABLE_DEPTH_LIMIT: usize = 128;

/// Default for [`VariableCoercionLimits::work_limit`]: 64 MiB.
pub const DEFAULT_VARIABLE_WORK_LIMIT: usize = 64 << 20;

/// Limits applied while coercing variable values.
///
/// Input object fields omitted from a value are filled from their default values, and
/// those defaults may omit fields with defaults of their own. A small value can therefore
/// coerce to a much larger or deeper one, so both limits apply to the coerced values,
/// defaults included.
///
/// ```
/// use reed_compiler::request::VariableCoercionLimits;
///
/// let limits = VariableCoercionLimits::default()
///     .depth_limit(64)
///     .work_limit(1 << 20);
/// assert_eq!(limits.depth_limit, 64);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VariableCoercionLimits {
    /// Maximum nesting of arrays and objects in each coerced variable value.
    ///
    /// Each array or object counts one level, including those inside custom scalar
    /// values and those filled in from default values; scalars and null count none.
    /// Provided values are checked before they are coerced, and coercion stops as soon
    /// as a filled-in default would nest deeper. Zero admits only scalar and null values.
    /// Defaults to [`DEFAULT_VARIABLE_DEPTH_LIMIT`].
    pub depth_limit: usize,
    /// Maximum work of all coerced variable values of one request.
    ///
    /// Work approximates the bytes that coerced values occupy in memory: every value
    /// node has a fixed cost by kind, input object fields add a cost each, and strings
    /// add their length in bytes. Coercion stops as soon as the total would exceed the
    /// limit. Defaults to [`DEFAULT_VARIABLE_WORK_LIMIT`].
    pub work_limit: usize,
}

impl Default for VariableCoercionLimits {
    fn default() -> Self {
        Self {
            depth_limit: DEFAULT_VARIABLE_DEPTH_LIMIT,
            work_limit: DEFAULT_VARIABLE_WORK_LIMIT,
        }
    }
}

impl VariableCoercionLimits {
    /// Sets [`depth_limit`](Self::depth_limit).
    pub fn depth_limit(mut self, depth_limit: usize) -> Self {
        self.depth_limit = depth_limit;
        self
    }

    /// Sets [`work_limit`](Self::work_limit).
    pub fn work_limit(mut self, work_limit: usize) -> Self {
        self.work_limit = work_limit;
        self
    }
}

/// Like [`coerce_variable_values`], with a limit on how deeply each variable value may
/// nest after coercion.
///
/// Uses the default [`VariableCoercionLimits::work_limit`]; see
/// [`coerce_variable_values_with_limits`].
pub fn coerce_variable_values_with_depth_limit(
    schema: &Valid<Schema>,
    operation: &Operation,
    values: &JsonMap,
    depth_limit: usize,
) -> Result<Valid<JsonMap>, RequestError> {
    coerce_variable_values_with_limits(
        schema,
        operation,
        values,
        VariableCoercionLimits::default().depth_limit(depth_limit),
    )
}

/// Like [`coerce_variable_values`], with explicit [`VariableCoercionLimits`].
///
/// A value that exceeds a limit is a request error. Coercion stops at that point, before
/// the rest of the value is built.
pub fn coerce_variable_values_with_limits(
    schema: &Valid<Schema>,
    operation: &Operation,
    values: &JsonMap,
    limits: VariableCoercionLimits,
) -> Result<Valid<JsonMap>, RequestError> {
    Ok(crate::resolvers::input_coercion::coerce_variable_values(
        schema, operation, values, limits,
    )?)
}

/// Work weights of coerced input values, shared with NecrassRs.
///
/// Not a stable API: weights and functions may change in any release.
#[doc(hidden)]
pub mod input_work {
    use crate::response::JsonValue;

    /// Work of a null, Boolean, number, enum, or string value, before string bytes.
    pub const SCALAR: usize = 256;
    /// Work of an array or object, before its items or fields.
    pub const CONTAINER: usize = 320;
    /// Work of each input object field, in addition to the work of its value.
    pub const OBJECT_FIELD: usize = 32;

    /// Work of `value` alone, without the items or fields it contains.
    pub fn node(value: &JsonValue) -> usize {
        match value {
            JsonValue::Array(_) | JsonValue::Object(_) => CONTAINER,
            JsonValue::String(string) => SCALAR.saturating_add(string.as_str().len()),
            _ => SCALAR,
        }
    }

    /// Total work of `value`, including every nested item and field.
    ///
    /// Equals the sum of [`node`] over every value node plus [`OBJECT_FIELD`] for every
    /// object field. Walks an explicit stack, so deep values cannot exhaust the call stack.
    pub fn value(value: &JsonValue) -> usize {
        let mut work = 0usize;
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            work = work.saturating_add(node(value));
            match value {
                JsonValue::Array(items) => pending.extend(items),
                JsonValue::Object(fields) => {
                    work = work.saturating_add(OBJECT_FIELD.saturating_mul(fields.len()));
                    pending.extend(fields.values());
                }
                _ => {}
            }
        }
        work
    }

    /// Nesting of arrays and objects in `value`; scalars and null count zero.
    ///
    /// Walks an explicit stack, so deep values cannot exhaust the call stack.
    pub fn depth(value: &JsonValue) -> usize {
        let mut deepest = 0;
        let mut pending = vec![(value, 0_usize)];
        while let Some((value, depth)) = pending.pop() {
            match value {
                JsonValue::Array(items) => {
                    deepest = deepest.max(depth + 1);
                    pending.extend(items.iter().map(|item| (item, depth + 1)));
                }
                JsonValue::Object(fields) => {
                    deepest = deepest.max(depth + 1);
                    pending.extend(fields.values().map(|field| (field, depth + 1)));
                }
                _ => {}
            }
        }
        deepest
    }
}

/// A [request error](https://spec.graphql.org/draft/#sec-Errors.Request-Errors) is an error
/// raised during an early phase of the [execution](https://spec.graphql.org/draft/#sec-Execution)
/// to indicate that the request as a whole is considered faulty.
///
/// A request error should cause the rest of execution to be aborted,
/// and result in a GraphQL response that does not have a `data` key.
/// This differs from a response with `"data": null` which can happen with
/// a [field error](https://spec.graphql.org/draft/#sec-Errors.Field-Errors)
/// on a non-null field whose ancestors fields are all also non-null.
/// In that case the `null` value
/// is [propagated](https://spec.graphql.org/draft/#sec-Handling-Field-Errors)
/// all the way to the entire response data.
#[derive(Debug, Clone)]
pub struct RequestError {
    pub(crate) message: String,
    pub(crate) location: Option<SourceSpan>,
    pub(crate) is_suspected_validation_bug: bool,
}

impl From<InputCoercionError> for RequestError {
    fn from(error: InputCoercionError) -> Self {
        match error {
            InputCoercionError::SuspectedValidationBug(SuspectedValidationBug {
                message,
                location,
            }) => Self {
                message,
                location,
                is_suspected_validation_bug: true,
            },
            InputCoercionError::ValueError { message, location } => Self {
                message,
                location,
                is_suspected_validation_bug: false,
            },
            InputCoercionError::LimitExceeded(limit) => Self {
                message: limit.message().to_owned(),
                location: None,
                is_suspected_validation_bug: false,
            },
        }
    }
}

impl RequestError {
    pub fn message(&self) -> impl std::fmt::Display + '_ {
        &self.message
    }

    pub fn location(&self) -> Option<SourceSpan> {
        self.location
    }

    pub fn to_graphql_error(&self, sources: &SourceMap) -> GraphQLError {
        let mut error = GraphQLError::new(&self.message, self.location, sources);
        if self.is_suspected_validation_bug {
            error
                .extensions
                .insert("APOLLO_SUSPECTED_VALIDATION_BUG", true.into());
        }
        error
    }
}
