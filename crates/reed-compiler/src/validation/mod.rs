//! Supporting APIs for [GraphQL validation](https://spec.graphql.org/October2021/#sec-Validation)
//! and other kinds of errors.

pub(crate) mod argument;
pub(crate) mod diagnostics;
pub(crate) mod directive;
pub(crate) mod enum_;
pub(crate) mod field;
pub(crate) mod fragment;
pub(crate) mod input_default;
pub(crate) mod input_object;
pub(crate) mod interface;
pub(crate) mod object;
pub(crate) mod operation;
pub(crate) mod scalar;
pub(crate) mod schema;
pub(crate) mod selection;
pub(crate) mod union_;
pub(crate) mod value;
pub(crate) mod variable;

use crate::collections::HashMap;
use crate::collections::HashSet;
use crate::collections::IndexSet;
use crate::coordinate::SchemaCoordinate;
use crate::diagnostic::CliReport;
use crate::diagnostic::Diagnostic;
use crate::diagnostic::ToCliReport;
use crate::executable::BuildError as ExecutableBuildError;
use crate::executable::ConflictingFieldArgument;
use crate::executable::ConflictingFieldName;
use crate::executable::ConflictingFieldType;
#[cfg(doc)]
use crate::executable::ExecutableDocument;
use crate::parser::SourceMap;
use crate::parser::SourceSpan;
use crate::response::GraphQLError;
use crate::schema::BuildError as SchemaBuildError;
use crate::schema::Implementers;
use crate::Name;
use crate::Node;
use crate::Schema;
use std::fmt;
use std::sync::Arc;
use std::sync::OnceLock;

/// Server-controlled limits for executable-document validation.
///
/// [`Default`] sets [`work_multiplier`](Self::work_multiplier) to 8 and
/// [`diagnostic_limit`](Self::diagnostic_limit) to
/// [`DEFAULT_DIAGNOSTIC_LIMIT`]. The effective work limit is the larger of
/// 2,048 or the weighted physical node count multiplied by the multiplier.
///
/// The struct is non-exhaustive, so build it from [`Default`] and the setters:
///
/// ```
/// use reed_compiler::validation::ValidationOptions;
///
/// let options = ValidationOptions::default()
///     .work_multiplier(16)
///     .diagnostic_limit(20);
/// assert_eq!(options.work_multiplier, 16);
/// ```
///
/// A struct expression does not compile outside this crate, even with
/// `..Default::default()`:
///
/// ```compile_fail,E0639
/// let options = reed_compiler::validation::ValidationOptions {
///     work_multiplier: 16,
///     ..Default::default()
/// };
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ValidationOptions {
    /// Maximum expanded validation work relative to physical document work.
    ///
    /// The effective limit is `max(2048, physical_work * work_multiplier)`.
    /// A value of zero applies only the 2,048-work minimum.
    /// Field-merging validation applies the same limit separately to its own
    /// work: the selections visited while merging the selection sets of fields
    /// selected into one response name, the copies of fields selected on an
    /// interface or union that join the fields of each object type selecting
    /// the same response name, and the steps spent comparing their argument
    /// values. A fragment is expanded once for all parents that
    /// select only the same fragment spreads; a parent that also selects fields
    /// of its own expands it again, even when another parent selects the same
    /// text. Each pair of fields is compared once.
    pub work_multiplier: usize,
    /// Maximum number of diagnostics reported for one document.
    ///
    /// When a document produces more, the excess diagnostics are discarded as
    /// they are found and the last reported diagnostic says that further
    /// errors were omitted, so the list never grows beyond this value.
    /// Diagnostics for exceeded parser or validation limits are kept in place
    /// of other diagnostics. A value of zero behaves like one.
    pub diagnostic_limit: usize,
}

/// Default for [`ValidationOptions::diagnostic_limit`].
pub const DEFAULT_DIAGNOSTIC_LIMIT: usize = 100;

impl Default for ValidationOptions {
    fn default() -> Self {
        Self {
            work_multiplier: 8,
            diagnostic_limit: DEFAULT_DIAGNOSTIC_LIMIT,
        }
    }
}

impl ValidationOptions {
    /// Sets [`work_multiplier`](Self::work_multiplier).
    pub fn work_multiplier(mut self, work_multiplier: usize) -> Self {
        self.work_multiplier = work_multiplier;
        self
    }

    /// Sets [`diagnostic_limit`](Self::diagnostic_limit).
    pub fn diagnostic_limit(mut self, diagnostic_limit: usize) -> Self {
        self.diagnostic_limit = diagnostic_limit;
        self
    }
}

#[cfg(test)]
thread_local! {
    static EXECUTABLE_VALIDATION_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn record_executable_validation_visit() {
    EXECUTABLE_VALIDATION_VISITS.with(|visits| visits.set(visits.get() + 1));
}

#[cfg(test)]
fn take_executable_validation_visits() -> usize {
    EXECUTABLE_VALIDATION_VISITS.with(|visits| visits.replace(0))
}

#[cfg(test)]
thread_local! {
    static ARGUMENT_COMPARISON_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn record_argument_comparison_work(work: usize) {
    ARGUMENT_COMPARISON_WORK.with(|total| total.set(total.get() + work));
}

#[cfg(test)]
fn take_argument_comparison_work() -> usize {
    ARGUMENT_COMPARISON_WORK.with(|total| total.replace(0))
}

#[cfg(test)]
thread_local! {
    static COMMON_PARENT_PAIR_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn record_common_parent_pair_check() {
    COMMON_PARENT_PAIR_CHECKS.with(|checks| checks.set(checks.get() + 1));
}

#[cfg(test)]
fn take_common_parent_pair_checks() -> usize {
    COMMON_PARENT_PAIR_CHECKS.with(|checks| checks.replace(0))
}

/// Wraps a [`Schema`] or [`ExecutableDocument`] to mark it
/// as [valid](https://spec.graphql.org/October2021/#sec-Validation).
///
/// This is obtained either by running validation with one of:
///
/// * [`Schema::parse_and_validate`]
/// * [`Schema::validate`]
/// * [`ExecutableDocument::parse_and_validate`]
/// * [`ExecutableDocument::validate`]
/// * [`coerce_variable_values`][crate::request::coerce_variable_values]
///
/// … or by explicitly skipping it with [`Valid::assume_valid`].
///
/// The schema or document inside `Valid<T>` is immutable (`&mut T` is not given out).
/// It can be extracted with [`into_inner`][Self::into_inner],
/// such as to mutate it then possibly re-validate it.
#[derive(Debug, Clone, Eq, PartialEq)]
#[repr(transparent)]
pub struct Valid<T>(pub(crate) T);

impl<T> Valid<T> {
    /// Construct a `Valid` document without actually running validation.
    ///
    /// This takes ownership of the document.
    /// See also [`assume_valid_ref`][Self::assume_valid_ref] which only requires a reference.
    ///
    /// The caller takes responsibility to ascertain that
    /// the document is known through some other means to be valid.
    /// For example, if it was loaded from some external storage
    /// where it was only stored after validation.
    pub fn assume_valid(document: T) -> Self {
        Self(document)
    }

    /// Mark a reference as `Valid` without actually running validation.
    ///
    /// See also [`assume_valid`][Self::assume_valid] returns an owned `Valid<T>`
    /// instead of only a reference.
    ///
    /// The caller takes responsibility to ascertain that
    /// the document is known through some other means to be valid.
    /// For example, if it was loaded from some external storage
    /// where it was only stored after validation.
    pub fn assume_valid_ref(document: &T) -> &Self {
        let ptr: *const T = document;
        let ptr: *const Valid<T> = ptr.cast();
        // SAFETY: `repr(transparent)` makes it valid to transmute `&T` to `&Valid<T>`:
        // <https://doc.rust-lang.org/nomicon/other-reprs.html#reprtransparent>
        unsafe { &*ptr }
    }

    /// Extract the schema or document, such as to mutate it then possibly re-validate it.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> std::ops::Deref for Valid<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> AsRef<T> for Valid<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T: fmt::Display> fmt::Display for Valid<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Shared context with things that may be used throughout executable validation.
#[derive(Debug)]
pub(crate) struct ExecutableValidationContext<'a> {
    /// When None, rules that require a schema to validate are disabled.
    schema: Option<&'a Schema>,
    /// `schema.implementers_map()` is expensive to compute. This caches it for reuse.
    implementers_map: OnceLock<HashMap<Name, Implementers>>,
}

impl<'a> ExecutableValidationContext<'a> {
    pub(crate) fn new(schema: Option<&'a Schema>) -> Self {
        Self {
            schema,
            implementers_map: Default::default(),
        }
    }

    /// Returns the schema to validate against, if any.
    pub(crate) fn schema(&self) -> Option<&'a Schema> {
        self.schema
    }

    /// Returns a cached reference to the implementers map.
    pub(crate) fn implementers_map(&self) -> &HashMap<Name, Implementers> {
        self.implementers_map.get_or_init(|| {
            self.schema
                .map(|schema| schema.implementers_map())
                .unwrap_or_default()
        })
    }

    /// Returns a context for operation validation.
    pub(crate) fn operation_context<'o>(
        &'o self,
        variables: variable::VariableScope<'o>,
    ) -> OperationValidationContext<'o> {
        OperationValidationContext {
            executable: self,
            variables,
            validated_fragments: HashSet::default(),
        }
    }
}

/// Shared context when validating things inside an operation.
#[derive(Debug)]
pub(crate) struct OperationValidationContext<'a> {
    /// Parent context. Using a reference so the `OnceLock` is shared between all operation
    /// contexts.
    executable: &'a ExecutableValidationContext<'a>,
    /// The variables defined for this operation.
    pub(crate) variables: variable::VariableScope<'a>,
    pub(crate) validated_fragments: HashSet<Name>,
}

impl<'a> OperationValidationContext<'a> {
    pub(crate) fn schema(&self) -> Option<&'a Schema> {
        self.executable.schema
    }

    /// Returns a cached reference to the implementers map.
    pub(crate) fn implementers_map(&self) -> &HashMap<Name, Implementers> {
        self.executable.implementers_map()
    }
}

/// A conversion failed with some errors, but also resulted in a partial document.
///
/// The [`Debug`][fmt::Debug] trait is implemented by forwarding to [`Self::errors`] and
/// ignoring [`Self::partial`].
/// This is so that the panic message prints (only) errors when [`.unwrap()`][Result::unwrap]
/// is called on a `Result<_, WithError<_>>` value as returned by various APIs.
pub struct WithErrors<T> {
    /// The partial result of the conversion.
    /// Some components may be missing,
    /// for example if an error causes them not to be representable in the target data structure.
    pub partial: T,

    /// Errors collected during the conversion.
    /// Should be non-empty when `WithError` is returned.
    pub errors: DiagnosticList,
}

impl<T> fmt::Debug for WithErrors<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.errors.fmt(f)
    }
}

impl<T> fmt::Display for WithErrors<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.errors.fmt(f)
    }
}

/// Returned as an error for situtations that should not happen with a valid schema or document.
///
/// Since the relevant APIs take [`Valid<_>`][crate::validation::Valid] parameters,
/// either reed-compiler has a validation bug
/// or [`assume_valid`][crate::validation::Valid::assume_valid] was used incorrectly.
///
/// Can be [converted][std::convert] to [`GraphQLError`],
/// which populates [`extensions`][GraphQLError::extensions]
/// with a `"APOLLO_SUSPECTED_VALIDATION_BUG": true` entry.
#[derive(Debug, Clone)]
pub(crate) struct SuspectedValidationBug {
    pub message: String,
    pub location: Option<SourceSpan>,
}

/// A collection of diagnostics returned by some validation method
#[derive(Clone)]
pub struct DiagnosticList {
    pub(crate) sources: SourceMap,
    diagnostics_data: Vec<DiagnosticData>,
    /// Maximum length of `diagnostics_data`; `usize::MAX` when unlimited.
    limit: usize,
    /// Whether diagnostics were discarded and the omission notice is recorded.
    omitted: bool,
}

// TODO(@goto-bus-stop) Can/should this be non-pub?
#[derive(thiserror::Error, Debug, Clone)]
#[error("{details}")]
pub struct DiagnosticData {
    location: Option<SourceSpan>,
    details: Details,
}

#[derive(thiserror::Error, Debug, Clone)]
pub(crate) enum Details {
    #[error("{message}")]
    ParserLimit { message: String },
    #[error("syntax error: {message}")]
    SyntaxError { message: String },
    #[error("{0}")]
    SchemaBuildError(SchemaBuildError),
    #[error("{0}")]
    ExecutableBuildError(ExecutableBuildError),
    // TODO: Merge ValidationError into this enum
    #[error(transparent)]
    CompilerDiagnostic(diagnostics::DiagnosticData),
    #[error("too much recursion")]
    RecursionLimitError,
    #[error("executable document requires too much validation work")]
    ValidationWorkLimitExceeded,
    #[error("too many errors; additional errors were omitted")]
    DiagnosticLimitExceeded,
}

impl Details {
    /// Whether this diagnostic reports an exceeded parser or validation limit.
    fn is_limit(&self) -> bool {
        matches!(
            self,
            Details::ParserLimit { .. }
                | Details::RecursionLimitError
                | Details::ValidationWorkLimitExceeded
        )
    }

    /// Whether this diagnostic is the notice that further diagnostics were omitted.
    fn is_omission(&self) -> bool {
        matches!(self, Details::DiagnosticLimitExceeded)
    }
}

impl DiagnosticData {
    /// Returns the internal error name for an (operation) validation error.
    /// This is meant for debugging apollo-rs, not for public consumption.
    #[doc(hidden)]
    pub fn unstable_error_name(&self) -> Option<&'static str> {
        match &self.details {
            Details::CompilerDiagnostic(diagnostic) => {
                use diagnostics::DiagnosticData::*;
                Some(match diagnostic {
                    RecursionError { .. } => "RecursionError",
                    UniqueVariable { .. } => "UniqueVariable",
                    UniqueArgument { .. } => "UniqueArgument",
                    UniqueInputValue { .. } => "UniqueInputValue",
                    UndefinedArgument { .. } => "UndefinedArgument",
                    UndefinedDefinition { .. } => "UndefinedDefinition",
                    UndefinedDirective { .. } => "UndefinedDirective",
                    UndefinedVariable { .. } => "UndefinedVariable",
                    UndefinedFragment { .. } => "UndefinedFragment",
                    UndefinedEnumValue { .. } => "UndefinedEnumValue",
                    UndefinedInputValue { .. } => "UndefinedInputValue",
                    MissingInterfaceField { .. } => "MissingInterfaceField",
                    RequiredArgument { .. } => "RequiredArgument",
                    RequiredField { .. } => "RequiredField",
                    TransitiveImplementedInterfaces { .. } => "TransitiveImplementedInterfaces",
                    OutputType { .. } => "OutputType",
                    InputType { .. } => "InputType",
                    VariableInputType { .. } => "VariableInputType",
                    QueryRootOperationType => "QueryRootOperationType",
                    UnusedVariable { .. } => "UnusedVariable",
                    RootOperationObjectType { .. } => "RootOperationObjectType",
                    DuplicateRootOperationType { .. } => "DuplicateRootOperationType",
                    UnionMemberObjectType { .. } => "UnionMemberObjectType",
                    UnsupportedLocation { .. } => "UnsupportedLocation",
                    UnsupportedValueType { .. } => "UnsupportedValueType",
                    IntCoercionError { .. } => "IntCoercionError",
                    FloatCoercionError { .. } => "FloatCoercionError",
                    UniqueDirective { .. } => "UniqueDirective",
                    MissingSubselection { .. } => "MissingSubselection",
                    InvalidFragmentTarget { .. } => "InvalidFragmentTarget",
                    InvalidFragmentSpread { .. } => "InvalidFragmentSpread",
                    UnusedFragment { .. } => "UnusedFragment",
                    DisallowedVariableUsage { .. } => "DisallowedVariableUsage",
                    RecursiveDirectiveDefinition { .. } => "RecursiveDirectiveDefinition",
                    RecursiveInterfaceDefinition { .. } => "RecursiveInterfaceDefinition",
                    RecursiveInputObjectDefinition { .. } => "RecursiveInputObjectDefinition",
                    RecursiveInputDefault { .. } => "RecursiveInputDefault",
                    NonNullableOneOfField { .. } => "NonNullableOneOfField",
                    OneOfFieldDefault { .. } => "OneOfFieldDefault",
                    DeprecatedRequiredInputValue { .. } => "DeprecatedRequiredInputValue",
                    DeprecatedImplementationField { .. } => "DeprecatedImplementationField",
                    OneOfInputObjectExtension { .. } => "OneOfInputObjectExtension",
                    BuiltInScalarSpecifiedBy { .. } => "BuiltInScalarSpecifiedBy",
                    InvalidOneOfSelection { .. } => "InvalidOneOfSelection",
                    RecursiveFragmentDefinition { .. } => "RecursiveFragmentDefinition",
                    DeeplyNestedType { .. } => "DeeplyNestedType",
                    EmptyFieldSet { .. } => "EmptyFieldSet",
                    EmptyValueSet { .. } => "EmptyValueSet",
                    EmptyMemberSet { .. } => "EmptyMemberSet",
                    EmptyInputValueSet { .. } => "EmptyInputValueSet",
                    ReservedName { .. } => "ReservedName",
                    InvalidImplementationFieldType { .. } => "InvalidImplementationFieldType",
                    MissingInterfaceFieldArgument { .. } => "MissingInterfaceFieldArgument",
                    InvalidImplementationFieldArgumentType { .. } => {
                        "InvalidImplementationFieldArgumentType"
                    }
                    ExtraRequiredImplementationFieldArgument { .. } => {
                        "ExtraRequiredImplementationFieldArgument"
                    }
                })
            }
            Details::ExecutableBuildError(error) => Some(match error {
                ExecutableBuildError::UndefinedField { .. } => "UndefinedField",
                ExecutableBuildError::TypeSystemDefinition { .. } => "TypeSystemDefinition",
                ExecutableBuildError::AmbiguousAnonymousOperation => "AmbiguousAnonymousOperation",
                ExecutableBuildError::OperationNameCollision { .. } => "OperationNameCollision",
                ExecutableBuildError::FragmentNameCollision { .. } => "FragmentNameCollision",
                ExecutableBuildError::UndefinedRootOperation { .. } => "UndefinedRootOperation",
                ExecutableBuildError::UndefinedTypeInNamedFragmentTypeCondition { .. } => {
                    "UndefinedTypeInNamedFragmentTypeCondition"
                }
                ExecutableBuildError::UndefinedTypeInInlineFragmentTypeCondition { .. } => {
                    "UndefinedTypeInInlineFragmentTypeCondition"
                }
                ExecutableBuildError::SubselectionOnScalarType { .. } => "SubselectionOnScalarType",
                ExecutableBuildError::SubselectionOnEnumType { .. } => "SubselectionOnEnumType",
                ExecutableBuildError::SubscriptionUsesMultipleFields { .. } => {
                    "SubscriptionUsesMultipleFields"
                }
                ExecutableBuildError::SubscriptionSelectsNoRootField { .. } => {
                    "SubscriptionSelectsNoRootField"
                }
                ExecutableBuildError::SubscriptionUsesIntrospection { .. } => {
                    "SubscriptionUsesIntrospection"
                }
                ExecutableBuildError::SubscriptionUsesConditionalSelection { .. } => {
                    "SubscriptionUsesConditionalSelection"
                }
                ExecutableBuildError::DuplicateDeferLabel { .. } => "DuplicateDeferLabel",
                ExecutableBuildError::DeferLabelMustNotBeVariable => "DeferLabelMustNotBeVariable",
                ExecutableBuildError::DeferOnRootMutationOrSubscriptionField { .. } => {
                    "DeferOnRootMutationOrSubscriptionField"
                }
                ExecutableBuildError::DeferInSubscriptionMustBeConditional => {
                    "DeferInSubscriptionMustBeConditional"
                }
                ExecutableBuildError::ConflictingFieldType(_) => "ConflictingFieldType",
                ExecutableBuildError::ConflictingFieldName(_) => "ConflictingFieldName",
                ExecutableBuildError::ConflictingFieldArgument(_) => "ConflictingFieldArgument",
            }),
            Details::RecursionLimitError => Some("RecursionLimitError"),
            Details::ValidationWorkLimitExceeded => Some("ValidationWorkLimitExceeded"),
            Details::DiagnosticLimitExceeded => Some("DiagnosticLimitExceeded"),
            _ => None,
        }
    }

    /// Returns an error message for this diagnostic, mimicking the graphql-js format.
    ///
    /// This is meant as a migration path for the Apollo Router, and use by other consumers
    /// is not supported.
    #[doc(hidden)]
    pub fn unstable_compat_message(&self) -> Option<String> {
        match &self.details {
            Details::CompilerDiagnostic(diagnostic) => {
                use diagnostics::DiagnosticData::*;
                match diagnostic {
                    RecursionError { .. }
                    | RecursiveInputDefault { .. }
                    | NonNullableOneOfField { .. }
                    | OneOfFieldDefault { .. }
                    | DeprecatedRequiredInputValue { .. }
                    | DeprecatedImplementationField { .. }
                    | OneOfInputObjectExtension { .. }
                    | BuiltInScalarSpecifiedBy { .. } => None,
                    InvalidOneOfSelection { .. } => None,
                    UniqueVariable { name, .. } => Some(format!(
                        r#"There can be only one variable named "${name}"."#
                    )),
                    UniqueArgument { name, .. } => {
                        Some(format!(r#"There can be only one argument named "{name}"."#))
                    }
                    UniqueInputValue { .. } => None,
                    UndefinedArgument {
                        name, coordinate, ..
                    } => Some(format!(
                        r#"Unknown argument "{name}" on field "{coordinate}"."#
                    )),
                    UndefinedDefinition { name } => Some(format!(r#"Unknown type "{name}"."#)),
                    UndefinedDirective { name } => Some(format!(r#"Unknown directive "@{name}"."#)),
                    UndefinedVariable { name } => {
                        Some(format!(r#"Variable "${name}" is not defined."#))
                    }
                    UndefinedFragment { name } => Some(format!(r#"Unknown fragment "{name}"."#)),
                    UndefinedEnumValue {
                        value, definition, ..
                    } => Some(format!(
                        r#"Value "{value}" does not exist in "{definition}" enum."#
                    )),
                    UndefinedInputValue {
                        value, definition, ..
                    } => Some(format!(
                        r#"Field "{value}" is not defined by type "{definition}"."#
                    )),
                    MissingInterfaceField { .. } => None,
                    RequiredArgument {
                        name,
                        coordinate,
                        expected_type,
                        ..
                    } => match coordinate {
                        SchemaCoordinate::FieldArgument(coordinate) => Some(format!(
                            r#"Field "{}" argument "{name}" of type "{expected_type}" is required, but it was not provided."#,
                            coordinate.field,
                        )),
                        SchemaCoordinate::DirectiveArgument(coordinate) => Some(format!(
                            r#"Directive "@{}" argument "{name}" of type "{expected_type}" is required, but it was not provided."#,
                            coordinate.directive,
                        )),
                        // It's always an argument coordinate so we don't need to handle other cases.
                        _ => None,
                    },
                    RequiredField {
                        coordinate,
                        expected_type,
                        ..
                    } => Some(format!(
                        r#"Field "{coordinate}" of required type "{expected_type}" was not provided."#
                    )),
                    TransitiveImplementedInterfaces { .. } => None,
                    OutputType { .. } => None,
                    InputType { .. } => None,
                    VariableInputType { name, ty, .. } => Some(format!(
                        r#"Variable "${name}" cannot be non-input type "{ty}"."#
                    )),
                    QueryRootOperationType => None,
                    UnusedVariable { name } => {
                        Some(format!(r#"Variable "${name}" is never used."#))
                    }
                    RootOperationObjectType { .. } => None,
                    DuplicateRootOperationType { .. } => None,
                    UnionMemberObjectType { .. } => None,
                    UnsupportedLocation { name, location, .. } => Some(format!(
                        r#"Directive "@{name}" may not be used on {location}."#
                    )),
                    UnsupportedValueType { ty, value, .. } => Some(format!(
                        r#"{} cannot represent value: {value}"#,
                        ty.inner_named_type()
                    )),
                    IntCoercionError { value } => {
                        let is_integer = value
                            .chars()
                            // The possible characters in "-1e+100"
                            .all(|c| matches!(c, '-' | '+' | 'e' | '0'..='9'));
                        if is_integer {
                            Some(format!(
                                r#"Int cannot represent non 32-bit signed integer value: {value}"#
                            ))
                        } else {
                            Some(format!(
                                r#"Int cannot represent non-integer value: {value}"#
                            ))
                        }
                    }
                    FloatCoercionError { value } => Some(format!(
                        r#"Float cannot represent non numeric value: {value}"#
                    )),
                    UniqueDirective { name, .. } => Some(format!(
                        r#"The directive "@{name}" can only be used once at this location."#
                    )),
                    MissingSubselection { coordinate, .. } => Some(format!(
                        r#"Field "{field}" of type "{ty}" must have a selection of subfields. Did you mean "{field} {{ ... }}"?"#,
                        ty = coordinate.ty,
                        field = coordinate.attribute,
                    )),
                    InvalidFragmentTarget { name, ty } => {
                        if let Some(name) = name {
                            Some(format!(
                                r#"Fragment "{name}" cannot condition on non composite type "{ty}"."#
                            ))
                        } else {
                            Some(format!(
                                r#"Fragment cannot condition on non composite type "{ty}"."#
                            ))
                        }
                    }
                    InvalidFragmentSpread {
                        name,
                        type_name,
                        type_condition,
                        ..
                    } => {
                        if let Some(name) = name {
                            Some(format!(
                                r#"Fragment "{name}" cannot be spread here as objects of type "{type_name}" can never be of type "{type_condition}"."#
                            ))
                        } else {
                            Some(format!(
                                r#"Fragment cannot be spread here as objects of type "{type_name}" can never be of type "{type_condition}"."#
                            ))
                        }
                    }
                    UnusedFragment { name } => Some(format!(r#"Fragment "{name}" is never used."#)),
                    DisallowedVariableUsage {
                        variable,
                        variable_type,
                        position_type,
                        ..
                    } => Some(format!(
                        r#"Variable "${variable}" of type "{variable_type}" used in position expecting type "{position_type}"."#
                    )),
                    RecursiveDirectiveDefinition { .. } => None,
                    RecursiveInterfaceDefinition { .. } => None,
                    RecursiveInputObjectDefinition { .. } => None,
                    RecursiveFragmentDefinition { name, trace, .. } => Some(format!(
                        r#"Cannot spread fragment "{name}" within itself via {}"#,
                        // Some inefficient allocation but :shrug:, not a big deal here
                        trace
                            .iter()
                            .map(|spread| format!(r#""{}""#, spread.fragment_name))
                            .collect::<Vec<_>>()
                            .join(", "),
                    )),
                    DeeplyNestedType { .. } => None,
                    EmptyFieldSet { .. } => None,
                    EmptyValueSet { .. } => None,
                    EmptyMemberSet { .. } => None,
                    EmptyInputValueSet { .. } => None,
                    ReservedName { .. } => None,
                    InvalidImplementationFieldType {
                        name,
                        interface,
                        field,
                        interface_type,
                        actual_type,
                        ..
                    } => Some(format!(
                        r#"Interface field {interface}.{field} expects type {interface_type} but {name}.{field} of type {actual_type} is not a proper subtype."#
                    )),
                    MissingInterfaceFieldArgument {
                        name,
                        interface,
                        field,
                        argument,
                        ..
                    } => Some(format!(
                        r#"Interface field argument {interface}.{field}({argument}:) expected but {name}.{field} does not provide it."#
                    )),
                    InvalidImplementationFieldArgumentType {
                        name,
                        interface,
                        field,
                        argument,
                        interface_type,
                        actual_type,
                        ..
                    } => Some(format!(
                        r#"Interface field {interface}.{field}({argument}:) expects type {interface_type} but {name}.{field}({argument}:) is type {actual_type}."#
                    )),
                    ExtraRequiredImplementationFieldArgument {
                        name,
                        interface,
                        field,
                        argument,
                        ..
                    } => Some(format!(
                        r#"Object field {name}.{field} includes required argument {argument} that is missing from the Interface field {interface}.{field}."#
                    )),
                }
            }
            Details::ExecutableBuildError(error) => match error {
                ExecutableBuildError::UndefinedField {
                    type_name,
                    field_name,
                    ..
                } => Some(format!(
                    r#"Cannot query field "{field_name}" on type "{type_name}"."#
                )),
                ExecutableBuildError::TypeSystemDefinition { name, .. } => {
                    if let Some(name) = name {
                        Some(format!(r#"The "{name}" definition is not executable."#))
                    } else {
                        // Among type system definitions, only schema definitions do have a name
                        Some("The schema definition is not executable.".to_string())
                    }
                }
                ExecutableBuildError::AmbiguousAnonymousOperation => {
                    Some("This anonymous operation must be the only defined operation.".to_string())
                }
                ExecutableBuildError::OperationNameCollision {
                    name_at_previous_location,
                } => Some(format!(
                    r#"There can be only one operation named "{name_at_previous_location}"."#
                )),
                ExecutableBuildError::FragmentNameCollision {
                    name_at_previous_location,
                } => Some(format!(
                    r#"There can be only one fragment named "{name_at_previous_location}"."#
                )),
                ExecutableBuildError::UndefinedRootOperation { operation_type } => Some(format!(
                    // no period unlike other messages :zany_face:
                    r#"The schema has no "{operation_type}" root type defined"#
                )),
                ExecutableBuildError::UndefinedTypeInNamedFragmentTypeCondition {
                    type_name,
                    ..
                }
                | ExecutableBuildError::UndefinedTypeInInlineFragmentTypeCondition {
                    type_name,
                    ..
                } => Some(format!(r#"Unknown type "{type_name}"."#)),
                ExecutableBuildError::SubselectionOnScalarType { type_name, path }
                | ExecutableBuildError::SubselectionOnEnumType { type_name, path } => {
                    #[allow(clippy::manual_map)]
                    if let Some(field) = path.nested_fields.last() {
                        Some(format!(
                            r#"Field "{field}" must not have a selection since type "{type_name}" has no subfields"#
                        ))
                    } else {
                        None // Can this happen?
                    }
                }
                ExecutableBuildError::SubscriptionUsesMultipleFields { name, .. } => {
                    if let Some(name) = name {
                        Some(format!(
                            r#"Subscription "{name}" must select only one top level field."#
                        ))
                    } else {
                        Some(
                            "Anonymous Subscription must select only one top level field."
                                .to_string(),
                        )
                    }
                }
                // graphql-js reports any count other than one with the same message.
                ExecutableBuildError::SubscriptionSelectsNoRootField { name } => {
                    if let Some(name) = name {
                        Some(format!(
                            r#"Subscription "{name}" must select only one top level field."#
                        ))
                    } else {
                        Some(
                            "Anonymous Subscription must select only one top level field."
                                .to_string(),
                        )
                    }
                }
                ExecutableBuildError::SubscriptionUsesIntrospection { name, .. } => {
                    if let Some(name) = name {
                        Some(format!(
                            r#"Subscription "{name}" must not select an introspection top level field."#
                        ))
                    } else {
                        Some("Anonymous Subscription must not select an introspection top level field."
                            .to_string())
                    }
                }
                ExecutableBuildError::SubscriptionUsesConditionalSelection { name, .. } => {
                    if let Some(name) = name {
                        Some(format!(
                            r#"Subscription "{name}" can not specify @skip or @include on root fields."#
                        ))
                    } else {
                        Some(
                            "Anonymous Subscription can not specify @skip or @include on root fields."
                                .to_string(),
                        )
                    }
                }
                ExecutableBuildError::ConflictingFieldType(inner) => {
                    let ConflictingFieldType {
                        alias,
                        original_type,
                        conflicting_type,
                        ..
                    } = &**inner;
                    Some(format!(
                        r#"Fields "{alias}" conflict because they return conflicting types "{original_type} and "{conflicting_type}". Use different aliases on the fields to fetch both if this was intentional."#
                    ))
                }
                ExecutableBuildError::ConflictingFieldName(inner) => {
                    let ConflictingFieldName {
                        alias,
                        original_selection,
                        conflicting_selection,
                        ..
                    } = &**inner;
                    Some(format!(
                        r#"Fields "{alias}" conflict because "{}" and "{}" are different fields. Use different aliases on the fields to fetch both if this was intentional."#,
                        original_selection.attribute, conflicting_selection.attribute
                    ))
                }
                ExecutableBuildError::ConflictingFieldArgument(inner) => {
                    let ConflictingFieldArgument { alias, .. } = &**inner;
                    Some(format!(
                        r#"Fields "{alias}" conflict because they have differing arguments. Use different aliases on the fields to fetch both if this was intentional."#
                    ))
                }
                ExecutableBuildError::DuplicateDeferLabel { .. } => Some(
                    r#"Value for arguments "defer(label:)" and "stream(label:)" must be unique across all Defer/Stream directive usages."#
                        .to_string(),
                ),
                ExecutableBuildError::DeferLabelMustNotBeVariable => Some(
                    r#"Argument "@defer(label:)" must be a static string."#.to_string(),
                ),
                ExecutableBuildError::DeferOnRootMutationOrSubscriptionField {
                    operation_type,
                } => Some(format!(
                    r#"Defer directive cannot be used on root {} type."#,
                    operation_type.name()
                )),
                ExecutableBuildError::DeferInSubscriptionMustBeConditional => Some(
                    "Defer directive not supported on subscription operations. Disable `@defer` by setting the `if` argument to `false`.".to_string(),
                ),
            },
            _ => None,
        }
    }
}

impl ToCliReport for DiagnosticData {
    fn location(&self) -> Option<SourceSpan> {
        self.location
    }

    fn report(&self, report: &mut CliReport) {
        if let Details::CompilerDiagnostic(diagnostic) = &self.details {
            diagnostic.report(self.location, report);
            return;
        }

        // Every case should also have a label at the main location
        // (preferably saying something not completely redundant with the main message)
        // and may have additional labels.
        // Labels are always optional because locations are always optional,
        // so essential information should be in the main message.
        match &self.details {
            Details::CompilerDiagnostic(_) => unreachable!(),
            Details::ParserLimit { message, .. } => report.with_label_opt(self.location, message),
            Details::SyntaxError { message, .. } => report.with_label_opt(self.location, message),
            Details::SchemaBuildError(err) => match err {
                SchemaBuildError::ExecutableDefinition { .. } => report.with_label_opt(
                    self.location,
                    "remove this definition, or use `parse_mixed()`",
                ),
                SchemaBuildError::SchemaDefinitionCollision {
                    previous_location, ..
                } => {
                    report.with_label_opt(*previous_location, "previous `schema` definition here");
                    report.with_label_opt(self.location, "`schema` redefined here");
                    report.with_help(
                        "merge this definition with the previous one, or use `extend schema`",
                    );
                }
                SchemaBuildError::DirectiveDefinitionCollision {
                    previous_location,
                    name,
                    ..
                } => {
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous definition of `@{name}` here"),
                    );
                    report.with_label_opt(self.location, format_args!("`@{name}` redefined here"));
                    report.with_help("remove or rename one of the definitions");
                }
                SchemaBuildError::TypeDefinitionCollision {
                    previous_location,
                    name,
                    ..
                } => {
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous definition of `{name}` here"),
                    );
                    report.with_label_opt(self.location, format_args!("`{name}` redefined here"));
                    report.with_help("remove or rename one of the definitions, or use `extend`");
                }
                SchemaBuildError::BuiltInScalarTypeRedefinition => {
                    report.with_label_opt(self.location, "remove this scalar definition");
                }
                SchemaBuildError::OrphanSchemaExtension => {
                    report.with_label_opt(self.location, "extension here")
                }
                SchemaBuildError::OrphanTypeExtension { .. } => {
                    report.with_label_opt(self.location, "extension here")
                }
                SchemaBuildError::OrphanDirectiveExtension { .. } => {
                    report.with_label_opt(self.location, "extension here")
                }
                SchemaBuildError::TypeExtensionKindMismatch { def_location, .. } => {
                    report.with_label_opt(*def_location, "type definition");
                    report.with_label_opt(self.location, "extension here")
                }
                SchemaBuildError::DuplicateRootOperation {
                    previous_location,
                    operation_type,
                    ..
                } => {
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous definition of `{operation_type}` here"),
                    );
                    report.with_label_opt(
                        self.location,
                        format_args!("`{operation_type}` redefined here"),
                    );
                }
                SchemaBuildError::DuplicateImplementsInterfaceInObject {
                    name_at_previous_location,
                    ..
                }
                | SchemaBuildError::DuplicateImplementsInterfaceInInterface {
                    name_at_previous_location,
                    ..
                } => {
                    let previous_location = &name_at_previous_location.location();
                    let name = name_at_previous_location;
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous implementation of `{name}` here"),
                    );
                    report.with_label_opt(
                        self.location,
                        format_args!("`{name}` implemented again here"),
                    );
                }
                SchemaBuildError::ObjectFieldNameCollision {
                    name_at_previous_location,
                    ..
                }
                | SchemaBuildError::InterfaceFieldNameCollision {
                    name_at_previous_location,
                    ..
                }
                | SchemaBuildError::EnumValueNameCollision {
                    name_at_previous_location,
                    ..
                }
                | SchemaBuildError::UnionMemberNameCollision {
                    name_at_previous_location,
                    ..
                }
                | SchemaBuildError::InputFieldNameCollision {
                    name_at_previous_location,
                    ..
                } => {
                    let previous_location = &name_at_previous_location.location();
                    let name = name_at_previous_location;
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous definition of `{name}` here"),
                    );
                    report.with_label_opt(self.location, format_args!("`{name}` redefined here"));
                }
            },
            Details::ExecutableBuildError(err) => match err {
                ExecutableBuildError::TypeSystemDefinition { .. } => report.with_label_opt(
                    self.location,
                    "remove this definition, or use `parse_mixed()`",
                ),
                ExecutableBuildError::AmbiguousAnonymousOperation => {
                    report.with_label_opt(self.location, "provide a name for this definition");
                    report.with_help(
                        "GraphQL requires operations to be named if the document has more than one",
                    );
                }
                ExecutableBuildError::OperationNameCollision {
                    name_at_previous_location,
                    ..
                }
                | ExecutableBuildError::FragmentNameCollision {
                    name_at_previous_location,
                    ..
                } => {
                    let previous_location = &name_at_previous_location.location();
                    let name = name_at_previous_location;
                    report.with_label_opt(
                        *previous_location,
                        format_args!("previous definition of `{name}` here"),
                    );
                    report.with_label_opt(self.location, format_args!("`{name}` redefined here"));
                }
                ExecutableBuildError::UndefinedRootOperation { operation_type, .. } => {
                    report.with_label_opt(
                        self.location,
                        format_args!(
                            "`{operation_type}` is not defined in the schema and is therefore not supported"
                        ),
                    );
                    report.with_help(format_args!(
                        "consider defining a `{operation_type}` root operation type in your schema"
                    ))
                }
                ExecutableBuildError::UndefinedTypeInNamedFragmentTypeCondition { .. } => {
                    report.with_label_opt(self.location, "type condition here")
                }
                ExecutableBuildError::UndefinedTypeInInlineFragmentTypeCondition {
                    path, ..
                } => {
                    report.with_label_opt(self.location, "type condition here");
                    report.with_note(format_args!("path to the inline fragment: `{path} → ...`"))
                }
                ExecutableBuildError::SubselectionOnScalarType { path, .. }
                | ExecutableBuildError::SubselectionOnEnumType { path, .. } => {
                    report.with_label_opt(self.location, "remove subselections here");
                    report.with_note(format_args!("path to the field: `{path}`"))
                }
                ExecutableBuildError::UndefinedField {
                    field_name,
                    type_name,
                    path,
                    ..
                } => {
                    report.with_label_opt(
                        self.location,
                        format_args!("field `{field_name}` selected here"),
                    );
                    report.with_label_opt(
                        type_name.location(),
                        format_args!("type `{type_name}` defined here"),
                    );
                    report.with_note(format_args!("path to the field: `{path}`"))
                }
                ExecutableBuildError::SubscriptionUsesMultipleFields { fields, .. } => {
                    report.with_label_opt(
                        self.location,
                        format_args!("subscription with {} root fields", fields.len()),
                    );
                    report.with_help(format_args!(
                        "There are {} root fields: {}. This is not allowed.",
                        fields.len(),
                        CommaSeparated(fields)
                    ));
                }
                ExecutableBuildError::SubscriptionSelectsNoRootField { .. } => {
                    report.with_label_opt(self.location, "subscription with no root fields");
                }
                ExecutableBuildError::SubscriptionUsesIntrospection { field, .. } => {
                    report.with_label_opt(
                        self.location,
                        format_args!("{field} is an introspection field"),
                    );
                }
                ExecutableBuildError::SubscriptionUsesConditionalSelection { .. } => {
                    report.with_label_opt(self.location, "conditional directive used here");
                }
                ExecutableBuildError::DuplicateDeferLabel {
                    original_location, ..
                } => {
                    report.with_label_opt(*original_location, "label first used here");
                    report.with_label_opt(self.location, "duplicate label used here");
                }
                ExecutableBuildError::DeferLabelMustNotBeVariable => {
                    report.with_label_opt(self.location, "variable used as label here");
                }
                ExecutableBuildError::DeferOnRootMutationOrSubscriptionField { operation_type } => {
                    report.with_label_opt(
                        self.location,
                        format_args!("`@defer` on a root {} selection", operation_type.name()),
                    );
                }
                ExecutableBuildError::DeferInSubscriptionMustBeConditional => {
                    report.with_label_opt(
                        self.location,
                        "`@defer` in a subscription must use `if: false` or `if: $variable`",
                    );
                }
                ExecutableBuildError::ConflictingFieldType(inner) => {
                    let ConflictingFieldType {
                        alias,
                        original_location,
                        original_coordinate,
                        original_type,
                        conflicting_location,
                        conflicting_coordinate,
                        conflicting_type,
                    } = &**inner;
                    report.with_label_opt(
                        *original_location,
                        format_args!(
                        "`{alias}` is selected from `{original_coordinate}: {original_type}` here"
                    ),
                    );
                    report.with_label_opt(
                    *conflicting_location,
                    format_args!("`{alias}` is selected from `{conflicting_coordinate}: {conflicting_type}` here"),
                );
                }
                ExecutableBuildError::ConflictingFieldArgument(inner) => {
                    let ConflictingFieldArgument {
                        alias,
                        original_location,
                        original_coordinate,
                        original_value,
                        conflicting_location,
                        conflicting_coordinate: _,
                        conflicting_value,
                    } = &**inner;
                    let argument = &original_coordinate.argument;
                    match (original_value, conflicting_value) {
                        (Some(_), Some(_)) => {
                            report.with_label_opt(
                                *original_location,
                                format_args!(
                                    "`{original_coordinate}` is used with one argument value here"
                                ),
                            );
                            report.with_label_opt(
                                *conflicting_location,
                                "but a different value here",
                            );
                        }
                        (Some(_), None) => {
                            report.with_label_opt(
                                *original_location,
                                format!("`{alias}` is selected with argument `{argument}` here",),
                            );
                            report.with_label_opt(
                                *conflicting_location,
                                format!("but argument `{argument}` is not provided here"),
                            );
                        }
                        (None, Some(_)) => {
                            report.with_label_opt(
                                *conflicting_location,
                                format!("`{alias}` is selected with argument `{argument}` here",),
                            );
                            report.with_label_opt(
                                *original_location,
                                format!("but argument `{argument}` is not provided here"),
                            );
                        }
                        (None, None) => unreachable!(),
                    }
                    report.with_help("The same name cannot be selected multiple times with different arguments, because it's not clear which set of arguments should be used to fill the response. If you intend to use diverging arguments, consider adding an alias to differentiate");
                }
                ExecutableBuildError::ConflictingFieldName(inner) => {
                    let ConflictingFieldName {
                        alias: field,
                        original_selection,
                        original_location,
                        conflicting_selection,
                        conflicting_location,
                    } = &**inner;
                    report.with_label_opt(
                        *original_location,
                        format_args!("`{field}` is selected from `{original_selection}` here"),
                    );
                    report.with_label_opt(
                        *conflicting_location,
                        format_args!("`{field}` is selected from `{conflicting_selection}` here"),
                    );

                    report.with_help("Both fields may be present on the schema type, so it's not clear which one should be used to fill the response");
                }
            },
            Details::RecursionLimitError
            | Details::ValidationWorkLimitExceeded
            | Details::DiagnosticLimitExceeded => {}
        }
    }
}

impl Diagnostic<'_, DiagnosticData> {
    /// Get a [`serde`]-serializable version of the current diagnostic. This method mimicks the
    /// shape and message of errors produced by graphql-js.
    ///
    /// This is only for use by the Apollo Router, any other consumer is not supported.
    #[doc(hidden)]
    pub fn unstable_to_json_compat(&self) -> GraphQLError {
        GraphQLError::new(
            self.error
                .unstable_compat_message()
                .unwrap_or_else(|| self.error.to_string()),
            self.error.location(),
            self.sources,
        )
    }
}

impl DiagnosticList {
    /// Creates an empty diagnostic list with the given source map.
    pub fn new(sources: SourceMap) -> Self {
        Self {
            sources,
            diagnostics_data: Vec::new(),
            limit: usize::MAX,
            omitted: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.diagnostics_data.is_empty()
    }

    pub fn len(&self) -> usize {
        self.diagnostics_data.len()
    }

    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = Diagnostic<'_, DiagnosticData>> + ExactSizeIterator {
        self.diagnostics_data
            .iter()
            .map(|data| data.to_diagnostic(&self.sources))
    }

    pub(crate) fn push(&mut self, location: Option<SourceSpan>, details: impl Into<Details>) {
        self.push_data(DiagnosticData {
            location,
            details: details.into(),
        })
    }

    /// Lowers the maximum number of diagnostics this list holds.
    ///
    /// Zero behaves like one, so a list that received a diagnostic never
    /// becomes empty. A limit lower than the current length discards the
    /// excess immediately.
    pub(crate) fn limit_to(&mut self, limit: usize) {
        self.limit = self.limit.min(limit.max(1));
        if self.diagnostics_data.len() > self.limit {
            let excess = std::mem::take(&mut self.diagnostics_data);
            self.omitted = false;
            for data in excess {
                self.push_data(data);
            }
        }
    }

    fn push_data(&mut self, data: DiagnosticData) {
        if matches!(data.details, Details::DiagnosticLimitExceeded) {
            // Only this list records its own omission notice.
            self.record_omission();
            return;
        }
        if self.diagnostics_data.len() < self.limit && !self.omitted {
            self.diagnostics_data.push(data);
            return;
        }
        self.record_omission();
        // A limit diagnostic explains why the document was rejected, so it
        // replaces the most recent ordinary diagnostic, or the omission
        // notice when no ordinary diagnostic is left, instead of being lost.
        if data.details.is_limit() {
            if let Some(index) = self
                .diagnostics_data
                .iter()
                .rposition(|kept| !kept.details.is_limit() && !kept.details.is_omission())
                .or_else(|| {
                    self.diagnostics_data
                        .iter()
                        .rposition(|kept| kept.details.is_omission())
                })
            {
                self.diagnostics_data[index] = data;
            }
        }
    }

    /// Replaces the most recent ordinary diagnostic with the omission notice.
    fn record_omission(&mut self) {
        if self.omitted {
            return;
        }
        self.omitted = true;
        let notice = DiagnosticData {
            location: None,
            details: Details::DiagnosticLimitExceeded,
        };
        if self.diagnostics_data.len() < self.limit {
            self.diagnostics_data.push(notice);
        } else if let Some(index) = self
            .diagnostics_data
            .iter()
            .rposition(|kept| !kept.details.is_limit())
        {
            self.diagnostics_data[index] = notice;
        }
        // Otherwise every kept diagnostic reports an exceeded limit, which
        // already explains the rejection, so the notice is left out.
    }

    /// Concatenate an `other` list of diagnostics into `self`, and sort them together.
    pub fn merge(&mut self, other: Self) {
        if !Arc::ptr_eq(&self.sources, &other.sources) {
            let sources = Arc::make_mut(&mut self.sources);
            for (&k, v) in &*other.sources {
                sources.entry(k).or_insert_with(|| v.clone());
            }
        }
        for data in other.diagnostics_data {
            self.push_data(data);
        }
        if other.omitted {
            self.record_omission();
        }
        self.sort()
    }

    fn sort(&mut self) {
        // The omission notice stays last.
        self.diagnostics_data.sort_by_key(|err| {
            (
                err.details.is_omission(),
                err.location.map(|loc| (loc.file_id(), loc.offset())),
            )
        });
    }

    pub(crate) fn into_result(mut self) -> Result<(), Self> {
        if self.diagnostics_data.is_empty() {
            Ok(())
        } else {
            self.sort();
            Err(self)
        }
    }

    pub(crate) fn into_result_with<T>(self, value: T) -> Result<T, WithErrors<T>> {
        match self.into_result() {
            Ok(()) => Ok(value),
            Err(errors) => Err(WithErrors {
                partial: value,
                errors,
            }),
        }
    }

    pub(crate) fn into_valid_result<T>(self, value: T) -> Result<Valid<T>, WithErrors<T>> {
        match self.into_result() {
            Ok(()) => Ok(Valid(value)),
            Err(errors) => Err(WithErrors {
                partial: value,
                errors,
            }),
        }
    }
}

/// Use Display formatting to output without colors: `format!("{diagnostics}")`
impl fmt::Display for DiagnosticList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for diagnostic in self.iter() {
            fmt::Display::fmt(&diagnostic, f)?
        }
        Ok(())
    }
}

/// Use Debug formatting to output with colors: `format!("{diagnostics:?}")`
impl fmt::Debug for DiagnosticList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for diagnostic in self.iter() {
            fmt::Debug::fmt(&diagnostic, f)?
        }
        Ok(())
    }
}

impl From<SchemaBuildError> for Details {
    fn from(value: SchemaBuildError) -> Self {
        Details::SchemaBuildError(value)
    }
}

impl From<ExecutableBuildError> for Details {
    fn from(value: ExecutableBuildError) -> Self {
        Details::ExecutableBuildError(value)
    }
}

impl From<diagnostics::DiagnosticData> for Details {
    fn from(value: diagnostics::DiagnosticData) -> Self {
        Details::CompilerDiagnostic(value)
    }
}

const DEFAULT_RECURSION_LIMIT: usize = 32;

/// Maximum composed selection depth of an operation or fragment definition.
///
/// The definition's own selection set has depth 1. Each non-empty selection set entered
/// through a field, an inline fragment, or a fragment spread adds one level, so fragment
/// spreads compose the depth of the fragments they reference. Executable validation rejects
/// deeper documents before its recursive walks run, and those walks use the same limit, so a
/// document within it never reaches their recursion guards.
pub(crate) const SELECTION_DEPTH_LIMIT: usize = 500;

#[derive(Debug, Clone, thiserror::Error)]
#[error("Recursion limit reached")]
#[non_exhaustive]
pub(crate) struct RecursionLimitError {}

/// Track recursion depth to prevent stack overflow.
#[derive(Debug)]
struct DepthCounter {
    value: usize,
    high: usize,
    limit: usize,
}

impl DepthCounter {
    fn new() -> Self {
        Self {
            value: 0,
            high: 0,
            limit: DEFAULT_RECURSION_LIMIT,
        }
    }

    fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    /// Return the actual API for tracking recursive uses.
    pub(crate) fn guard(&mut self) -> DepthGuard<'_> {
        DepthGuard(self)
    }
}

/// Track call depth in a recursive function.
///
/// Pass the result of `guard.increment()` to recursive calls. When a guard is dropped,
/// its value is decremented.
struct DepthGuard<'a>(&'a mut DepthCounter);

impl DepthGuard<'_> {
    /// Mark that we are recursing. If we reached the limit, return an error.
    fn increment(&mut self) -> Result<DepthGuard<'_>, RecursionLimitError> {
        self.0.value += 1;
        self.0.high = self.0.high.max(self.0.value);
        if self.0.value > self.0.limit {
            Err(RecursionLimitError {})
        } else {
            Ok(DepthGuard(self.0))
        }
    }
}

impl Drop for DepthGuard<'_> {
    fn drop(&mut self) {
        // This may already be 0 if it's the original `counter.guard()` result, but that's fine
        self.0.value = self.0.value.saturating_sub(1);
    }
}

/// Track used names in a recursive function.
#[derive(Debug)]
struct RecursionStack {
    seen: IndexSet<Name>,
    high: usize,
    limit: usize,
}

impl RecursionStack {
    fn new() -> Self {
        Self {
            seen: IndexSet::with_hasher(Default::default()),
            high: 0,
            limit: DEFAULT_RECURSION_LIMIT,
        }
    }

    fn with_root(root: Name) -> Self {
        let mut stack = Self::new();
        stack.seen.insert(root);
        stack
    }

    fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    /// Return the actual API for tracking recursive uses.
    pub(crate) fn guard(&mut self) -> RecursionGuard<'_> {
        RecursionGuard(self)
    }
}

/// Track used names in a recursive function.
///
/// Pass the result of `guard.push(name)` to recursive calls. Use `guard.contains(name)` to check
/// if the name was used somewhere up the call stack. When a guard is dropped, its name is removed
/// from the list.
struct RecursionGuard<'a>(&'a mut RecursionStack);

impl RecursionGuard<'_> {
    /// Mark that we saw a name. If there are too many names, return an error.
    fn push(&mut self, name: &Name) -> Result<RecursionGuard<'_>, RecursionLimitError> {
        let new = self.0.seen.insert(name.clone());
        debug_assert!(
            new,
            "cannot push the same name twice to RecursionGuard, check contains() first"
        );
        self.0.high = self.0.high.max(self.0.seen.len());
        if self.0.seen.len() > self.0.limit {
            Err(RecursionLimitError {})
        } else {
            Ok(RecursionGuard(self.0))
        }
    }

    /// Check if we saw a name somewhere up the call stack.
    fn contains(&self, name: &Name) -> bool {
        self.0.seen.contains(name)
    }

    /// Return the name where we started.
    fn first(&self) -> Option<&Name> {
        self.0.seen.first()
    }
}

impl Drop for RecursionGuard<'_> {
    fn drop(&mut self) {
        // This may already be empty if it's the original `stack.guard()` result, but that's fine
        let _ = self.0.seen.pop();
    }
}

/// Errors that can happen when chasing potentially cyclical references.
#[derive(Debug, Clone, thiserror::Error)]
enum CycleError<T> {
    /// Detected a cycle, value contains the path from the offending node back to the node where we
    /// started.
    #[error("Cycle detected")]
    Recursed(Vec<Node<T>>),
    /// Ran into recursion limit before a cycle could be detected.
    #[error(transparent)]
    Limit(#[from] RecursionLimitError),
}

impl<T> CycleError<T> {
    fn trace(mut self, node: &Node<T>) -> Self {
        if let Self::Recursed(trace) = &mut self {
            trace.push(node.clone());
        }
        self
    }
}

struct CommaSeparated<'a, It>(&'a It);
impl<'a, T, It> fmt::Display for CommaSeparated<'a, It>
where
    T: fmt::Display,
    &'a It: IntoIterator<Item = T>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut it = self.0.into_iter();
        if let Some(element) = it.next() {
            element.fmt(f)?;
        }
        for element in it {
            f.write_str(", ")?;
            element.fmt(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod validation_work_regression {
    use super::take_argument_comparison_work;
    use super::take_common_parent_pair_checks;
    use super::take_executable_validation_visits;
    use crate::validation::ValidationOptions;
    use crate::{ExecutableDocument, Schema};

    #[test]
    fn shared_fragments_do_not_multiply_validation_visits() {
        let schema = Schema::parse_and_validate(
            "type Query { immediate(value: Int!): Int! }",
            "schema.graphql",
        )
        .unwrap();
        let selections = (0..128)
            .map(|index| format!("f{index}: immediate(value: {index})"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut single_wide =
            format!("query Main {{ immediate(value: 0) }} query Wide {{ {selections} }}");
        let mut shared_fragment = String::from("query Main { immediate(value: 0) }");
        for index in 0..32 {
            single_wide.push_str(&format!(" query Extra{index} {{ immediate(value: 0) }}"));
            shared_fragment.push_str(&format!(" query Extra{index} {{ ...Shared }}"));
        }
        shared_fragment.push_str(&format!(" fragment Shared on Query {{ {selections} }}"));

        assert!(
            ExecutableDocument::parse_and_validate(
                &schema,
                "query Main { immediate(value: 0) } query Extra { ...Shared } fragment Shared on Query { immediate(value: 0) }",
                "small_shared.graphql",
            )
            .is_ok()
        );
        assert!(
            ExecutableDocument::parse(&schema, shared_fragment.clone(), "shared.graphql").is_ok()
        );
        take_executable_validation_visits();
        ExecutableDocument::parse_and_validate(&schema, single_wide, "single.graphql").unwrap();
        let single_visits = take_executable_validation_visits();
        let invalid_fragment =
            shared_fragment.replace(&selections, &selections.replace("value:", "unknown:"));
        let shared_result =
            ExecutableDocument::parse_and_validate(&schema, shared_fragment, "shared.graphql");
        let shared_visits = take_executable_validation_visits();
        if let Err(error) = &shared_result {
            assert!(error
                .errors
                .to_string()
                .contains("too much validation work"));
        }

        // A validation-work guard may reject the shared document before repeated traversal.
        assert!(
            shared_result.is_err() || shared_visits <= single_visits * 2,
            "shared fragment validation visited {shared_visits} selections; single wide operation visited {single_visits}"
        );

        let invalid_errors =
            ExecutableDocument::parse_and_validate(&schema, invalid_fragment, "invalid.graphql")
                .unwrap_err()
                .errors;
        assert!(invalid_errors
            .to_string()
            .contains("too much validation work"));
        assert!(
            invalid_errors.len() <= 129,
            "{} diagnostics",
            invalid_errors.len()
        );
    }

    #[test]
    fn shared_fragment_directive_arguments_do_not_multiply_diagnostics() {
        let schema =
            Schema::parse_and_validate("type Query { immediate: Int }", "schema.graphql").unwrap();
        let arguments = (0..128)
            .map(|index| format!("a{index}: 0"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut document = String::from("query Main { immediate }");
        for index in 0..32 {
            document.push_str(&format!(" query Extra{index} {{ ...Shared }}"));
        }
        document.push_str(&format!(
            " fragment Shared on Query @skip(if: false, {arguments}) {{ immediate }}"
        ));

        let errors = ExecutableDocument::parse_and_validate(&schema, document, "query.graphql")
            .unwrap_err()
            .errors;
        assert!(errors.to_string().contains("too much validation work"));
        assert!(errors.len() <= 129, "{} diagnostics", errors.len());
    }

    #[test]
    fn shared_field_arguments_do_not_multiply_diagnostics() {
        let schema =
            Schema::parse_and_validate("type Query { immediate: Int }", "schema.graphql").unwrap();
        let arguments = (0..128)
            .map(|index| format!("a{index}: 0"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut document = String::from("query Main { immediate }");
        for index in 0..32 {
            document.push_str(&format!(" query Extra{index} {{ ...Shared }}"));
        }
        document.push_str(&format!(
            " fragment Shared on Query {{ immediate({arguments}) }}"
        ));

        let errors = ExecutableDocument::parse_and_validate(&schema, document, "query.graphql")
            .unwrap_err()
            .errors;
        assert!(errors.to_string().contains("too much validation work"));
        assert!(errors.len() <= 129, "{} diagnostics", errors.len());
    }

    const WIDE_ARGUMENT_SCHEMA: &str =
        "scalar JSON type Query { wide(a: JSON): Int nested: Query hello: Int }";

    /// A fragment selecting `wide` twice with object arguments of `keys` fields, listed in
    /// opposite orders, spread under `parents` parents that each add a distinct field so that
    /// no merged field set is shared between parents.
    fn repeated_wide_argument_document(keys: usize, parents: usize, last_value: &str) -> String {
        let forward = (0..keys)
            .map(|index| format!("k{index}: \"\""))
            .collect::<Vec<_>>()
            .join(" ");
        let reverse = (0..keys)
            .rev()
            .map(|index| match index {
                0 => format!("k0: {last_value}"),
                _ => format!("k{index}: \"\""),
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut document = String::from("{");
        for index in 0..parents {
            document.push_str(&format!(" p{index}: nested {{ ...Wide x{index}: hello }}"));
        }
        document.push_str(&format!(
            " }} fragment Wide on Query {{ wide(a: {{{forward}}}) wide(a: {{{reverse}}}) }}"
        ));
        document
    }

    #[test]
    fn shared_wide_argument_comparisons_are_not_repeated() {
        let schema = Schema::parse_and_validate(WIDE_ARGUMENT_SCHEMA, "schema.graphql").unwrap();
        let keys = 1000;

        take_argument_comparison_work();
        let equal = repeated_wide_argument_document(keys, 300, "\"\"");
        ExecutableDocument::parse_and_validate(&schema, equal, "equal.graphql").unwrap();
        let work = take_argument_comparison_work();
        assert!(
            work <= 4 * keys,
            "equal arguments took {work} comparison steps for {keys} keys"
        );

        let different = repeated_wide_argument_document(keys, 300, "\"different\"");
        let errors =
            ExecutableDocument::parse_and_validate(&schema, different, "different.graphql")
                .unwrap_err()
                .errors;
        let work = take_argument_comparison_work();
        assert!(
            work <= 4 * keys,
            "different arguments took {work} comparison steps for {keys} keys"
        );
        assert_eq!(
            errors
                .iter()
                .filter(|error| error
                    .error
                    .to_string()
                    .contains("conflicting field arguments"))
                .count(),
            1,
            "{errors}"
        );
    }

    #[test]
    fn argument_comparisons_respect_validation_work_limit() {
        let schema = Schema::parse_and_validate(WIDE_ARGUMENT_SCHEMA, "schema.graphql").unwrap();
        let list = (0..16).map(|_| "0").collect::<Vec<_>>().join(", ");
        // Every parent's own `wide` field is compared with each `wide` field of the shared
        // fragment, so the distinct comparisons grow with parents times fragment fields.
        let mut document = String::from("{");
        for index in 0..64 {
            document.push_str(&format!(
                " p{index}: nested {{ wide(a: [{list}]) ...Shared }}"
            ));
        }
        document.push_str(" } fragment Shared on Query {");
        for _ in 0..64 {
            document.push_str(&format!(" wide(a: [{list}])"));
        }
        document.push_str(" }");

        let errors = ExecutableDocument::parse_and_validate(&schema, &document, "query.graphql")
            .unwrap_err()
            .errors;
        assert!(
            errors.to_string().contains("too much validation work"),
            "{errors}"
        );
        assert_eq!(errors.len(), 1, "{errors}");

        let options = ValidationOptions {
            work_multiplier: 1000,
            ..ValidationOptions::default()
        };
        ExecutableDocument::parse_and_validate_with_options(
            &schema,
            document,
            "query.graphql",
            options,
        )
        .unwrap();
    }

    const NESTED_SCHEMA: &str = "type Query { a: Int nested: Query }";

    /// A fragment selecting `a` `fields` times, spread under `parents` parents. With
    /// `own_field`, every parent also selects `a` itself, so no two parents merge the same
    /// fields.
    fn fragment_under_parents(fields: usize, parents: usize, own_field: bool) -> String {
        let own = if own_field { "a " } else { "" };
        let mut document = String::from("{");
        for index in 0..parents {
            document.push_str(&format!(" p{index}: nested {{ {own}...Shared }}"));
        }
        document.push_str(" } fragment Shared on Query {");
        document.push_str(&" a".repeat(fields));
        document.push_str(" }");
        document
    }

    #[test]
    fn fragment_expanded_under_many_parents_fails_closed() {
        let schema = Schema::parse_and_validate(NESTED_SCHEMA, "schema.graphql").unwrap();
        let (fields, parents) = (1000, 1000);
        let document = fragment_under_parents(fields, parents, true);

        take_executable_validation_visits();
        let errors = ExecutableDocument::parse_and_validate(&schema, &document, "query.graphql")
            .unwrap_err()
            .errors;
        let visits = take_executable_validation_visits();
        assert!(
            errors.to_string().contains("too much validation work"),
            "{errors}"
        );
        assert_eq!(errors.len(), 1, "{errors}");
        // Expanding the fragment for every parent would visit `fields * parents` selections.
        let selections = fields + 3 * parents;
        assert!(
            visits <= 16 * selections,
            "validation visited {visits} selections for {selections} selections in the document"
        );

        let options = ValidationOptions {
            work_multiplier: 1000,
            ..ValidationOptions::default()
        };
        ExecutableDocument::parse_and_validate_with_options(
            &schema,
            fragment_under_parents(100, 100, true),
            "query.graphql",
            options,
        )
        .unwrap();
    }

    #[test]
    fn fragment_expansion_is_shared_between_parents() {
        let schema = Schema::parse_and_validate(NESTED_SCHEMA, "schema.graphql").unwrap();
        let (fields, parents) = (1000, 1000);
        let document = fragment_under_parents(fields, parents, false);

        take_executable_validation_visits();
        ExecutableDocument::parse_and_validate(&schema, &document, "query.graphql").unwrap();
        let visits = take_executable_validation_visits();
        let selections = fields + 2 * parents;
        assert!(
            visits <= 16 * selections,
            "validation visited {visits} selections for {selections} selections in the document"
        );
    }

    #[test]
    fn shared_response_name_groups_are_checked_once() {
        // `x` is selected from the interface and from every implementing type in a fragment
        // spread under many parents, so each parent's merged fields contain the same group of
        // `x` fields, copied into one group per implementing type.
        let (abstract_fields, types, parents) = (40, 40, 40);
        let mut sdl = String::from("interface I { x: Int } type Query { i: I nested: Query }");
        for index in 0..types {
            sdl.push_str(&format!(" type T{index} implements I {{ x: Int }}"));
        }
        let schema = Schema::parse_and_validate(&sdl, "schema.graphql").unwrap();
        let mut document = String::from("{");
        for index in 0..parents {
            document.push_str(&format!(
                " p{index}: nested {{ i {{ own{index}: x }} ...Shared }}"
            ));
        }
        document.push_str(" } fragment Shared on Query { i {");
        document.push_str(&" x".repeat(abstract_fields));
        for index in 0..types {
            document.push_str(&format!(" ... on T{index} {{ x }}"));
        }
        document.push_str(" } }");

        let options = ValidationOptions {
            work_multiplier: 1000,
            ..ValidationOptions::default()
        };
        take_common_parent_pair_checks();
        ExecutableDocument::parse_and_validate_with_options(
            &schema,
            document,
            "query.graphql",
            options,
        )
        .unwrap();
        let checks = take_common_parent_pair_checks();
        // Checking the group again for every parent would compare
        // `parents * types * abstract_fields` pairs.
        let group_pairs = types * (abstract_fields + 1);
        assert!(
            checks <= 2 * group_pairs + 8 * parents,
            "compared {checks} field pairs; one check of the shared group compares {group_pairs}"
        );
    }
}

#[cfg(test)]
mod diagnostic_limit_regression {
    use super::ValidationOptions;
    use super::DEFAULT_DIAGNOSTIC_LIMIT;
    use crate::parser::Parser;
    use crate::{ExecutableDocument, Schema};

    const OMITTED: &str = "too many errors; additional errors were omitted";

    fn schema() -> crate::validation::Valid<Schema> {
        Schema::parse_and_validate(
            "type Query { me: User } type User { friend: User name: String }",
            "schema.graphql",
        )
        .unwrap()
    }

    fn undefined_fields(count: usize) -> String {
        format!("{{ me {{ friend {{ {} }} }} }}", "x ".repeat(count))
    }

    fn messages(errors: &super::DiagnosticList) -> Vec<String> {
        errors.iter().map(|error| error.error.to_string()).collect()
    }

    #[test]
    fn default_limit_bounds_undefined_field_diagnostics() {
        let errors =
            ExecutableDocument::parse_and_validate(&schema(), undefined_fields(5_000), "q.graphql")
                .unwrap_err()
                .errors;
        let messages = messages(&errors);
        assert_eq!(messages.len(), DEFAULT_DIAGNOSTIC_LIMIT);
        assert_eq!(messages.last().unwrap(), OMITTED);
        assert!(messages[..DEFAULT_DIAGNOSTIC_LIMIT - 1]
            .iter()
            .all(|message| message.contains("does not have a field `x`")));
    }

    #[test]
    fn document_at_the_limit_reports_every_diagnostic() {
        let errors = ExecutableDocument::parse_and_validate(
            &schema(),
            undefined_fields(DEFAULT_DIAGNOSTIC_LIMIT),
            "q.graphql",
        )
        .unwrap_err()
        .errors;
        let messages = messages(&errors);
        assert_eq!(messages.len(), DEFAULT_DIAGNOSTIC_LIMIT);
        assert!(!messages.iter().any(|message| message == OMITTED));
    }

    #[test]
    fn configured_limit_applies_to_built_and_validated_documents() {
        let ast = Parser::new()
            .parse_ast(undefined_fields(50), "q.graphql")
            .unwrap();
        for (limit, expected) in [(3, 3), (1, 1), (0, 1)] {
            let options = ValidationOptions {
                diagnostic_limit: limit,
                ..ValidationOptions::default()
            };
            let errors = ast
                .to_executable_validate_with_options(&schema(), options)
                .unwrap_err()
                .errors;
            let messages = messages(&errors);
            assert_eq!(messages.len(), expected, "limit {limit}");
            assert_eq!(messages.last().unwrap(), OMITTED, "limit {limit}");
        }
    }

    #[test]
    fn parser_limit_keeps_the_token_limit_diagnostic() {
        let parse = |limit| {
            let errors = Parser::new()
                .token_limit(1_000)
                .diagnostic_limit(limit)
                .parse_ast("?".repeat(10_000), "q.graphql")
                .unwrap_err()
                .errors;
            messages(&errors)
        };
        let messages = parse(5);
        assert_eq!(messages.len(), 5);
        assert!(messages
            .iter()
            .any(|message| message.contains("token limit reached")));
        assert_eq!(messages.last().unwrap(), OMITTED);

        let messages = parse(1);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("token limit reached"), "{messages:?}");
    }
}
