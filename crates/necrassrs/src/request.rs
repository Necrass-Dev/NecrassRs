use reed_compiler::{
    ExecutableDocument, Node,
    ast::{Definition, Document, OperationType},
    executable::Operation,
    request::{VariableCoercionLimits, coerce_variable_values_with_limits},
    response::{GraphQLError, JsonMap},
    validation::{Valid, ValidationOptions},
};

/// An owned GraphQL document, optional operation name, and variable values.
///
/// Construction does not validate input. [`crate::execute`] parses and validates
/// the document, selects an operation, and coerces variables before dispatch.
///
/// ```
/// use necrassrs::{JsonMap, Request};
/// let mut variables = JsonMap::new();
/// variables.insert("name", "Sheri".into());
/// let request = Request::new("query Greeting($name: String!) { hello(name: $name) }")
///     .with_operation_name("Greeting")
///     .with_variables(variables);
/// ```
pub struct Request {
    document: String,
    operation_name: Option<String>,
    variables: JsonMap,
    mutations_allowed: bool,
}

impl Request {
    /// Stores a document with no operation name and an empty variable map.
    pub fn new(document: impl Into<String>) -> Self {
        Self {
            document: document.into(),
            operation_name: None,
            variables: JsonMap::default(),
            mutations_allowed: true,
        }
    }

    /// Selects an operation by name, replacing any previous selection.
    ///
    /// Required when the document contains multiple operations. Unknown names
    /// produce request errors during execution.
    pub fn with_operation_name(mut self, operation_name: impl Into<String>) -> Self {
        self.operation_name = Some(operation_name.into());
        self
    }

    /// Replaces all variable values. Keys are variable names without `$`.
    ///
    /// Omitted entries and explicit JSON nulls remain distinct during coercion.
    pub fn with_variables(mut self, variables: JsonMap) -> Self {
        self.variables = variables;
        self
    }

    /// Sets whether the selected operation may be a mutation. Requests allow
    /// mutations by default.
    ///
    /// When disallowed, execution parses and validates the document, selects the
    /// operation, and rejects a mutation with a request error before coercing
    /// variables or calling a resolver; [`Response::is_mutation_not_allowed`]
    /// then returns `true`. HTTP adapters disallow mutations for GET requests,
    /// because GraphQL over HTTP forbids executing a mutation over GET.
    ///
    /// [`Response::is_mutation_not_allowed`]: crate::Response::is_mutation_not_allowed
    pub fn with_mutations_allowed(mut self, allowed: bool) -> Self {
        self.mutations_allowed = allowed;
        self
    }

    /// Returns the selected operation type when syntax and operation selection are unambiguous.
    ///
    /// Schema validation and variable coercion remain part of execution.
    ///
    /// This parses the document again with the default parser settings, not the
    /// `ExecutionOptions` used for execution, so it is only an estimate. Use
    /// [`Request::with_mutations_allowed`] to keep a method from executing
    /// mutations.
    #[deprecated(
        since = "0.4.12",
        note = "parses with default parser settings; use `Request::with_mutations_allowed` to reject mutations"
    )]
    pub fn operation_type(&self) -> Option<OperationType> {
        let document = Document::parse(self.document.as_str(), "request.graphql").ok()?;
        let mut operations = document.definitions.iter().filter_map(|definition| {
            let Definition::OperationDefinition(operation) = definition else {
                return None;
            };
            match self.operation_name.as_deref() {
                Some(name) if operation.name.as_deref() == Some(name) => Some(operation),
                Some(_) => None,
                None => Some(operation),
            }
        });
        let operation = operations.next()?;
        operations
            .next()
            .is_none()
            .then_some(operation.operation_type)
    }
}

#[derive(Debug)]
pub(crate) struct PreparedRequest {
    pub(crate) document: Valid<ExecutableDocument>,
    pub(crate) operation: Node<Operation>,
    pub(crate) provided_variables: JsonMap,
    pub(crate) variables: Valid<JsonMap>,
    /// GraphQL literals for coerced variables, keyed by variable name. Filled by
    /// `execution::prepare_variable_literals` before execution.
    pub(crate) variable_literals:
        std::collections::HashMap<reed_compiler::Name, Node<reed_compiler::ast::Value>>,
    /// Request-scoped argument coercion cache and work budget.
    pub(crate) argument_work: crate::execution::ArgumentWork,
    /// Request-scoped field and list item budget.
    pub(crate) execution_budget: crate::execution::ExecutionBudget,
}

pub(crate) struct PreparedOperation {
    pub(crate) document: Valid<ExecutableDocument>,
    pub(crate) operation: Node<Operation>,
}

#[derive(Debug)]
pub(crate) struct RequestError {
    pub(crate) errors: Vec<GraphQLError>,
    pub(crate) syntax_error: bool,
    pub(crate) mutation_not_allowed: bool,
}

impl From<Vec<GraphQLError>> for RequestError {
    fn from(errors: Vec<GraphQLError>) -> Self {
        Self {
            errors,
            syntax_error: false,
            mutation_not_allowed: false,
        }
    }
}

#[cfg(test)]
pub(crate) fn prepare_request(
    schema: &Valid<reed_compiler::Schema>,
    request: &Request,
) -> Result<PreparedRequest, RequestError> {
    let options = crate::ExecutionOptions::default();
    let ast = parse_request(request, options.token_limit, options.request_error_limit)?;
    let operation = validate_request(schema, request, ast, ValidationOptions::default())?;
    let mut prepared = coerce_request_variables(schema, request, operation, &options)?;
    crate::execution::prepare_variable_literals(schema, &mut prepared, |_, _, _, _| Ok(()))
        .map_err(|error| RequestError::from(vec![*error]))?;
    Ok(prepared)
}

pub(crate) fn parse_request(
    request: &Request,
    token_limit: usize,
    error_limit: usize,
) -> Result<Document, RequestError> {
    Document::parser()
        .token_limit(token_limit)
        .diagnostic_limit(error_limit)
        .parse_ast(request.document.as_str(), "request.graphql")
        .map_err(|error| RequestError {
            errors: error
                .errors
                .iter()
                .map(|diagnostic| diagnostic.to_json())
                .collect(),
            syntax_error: true,
            mutation_not_allowed: false,
        })
}

pub(crate) fn validate_request(
    schema: &Valid<reed_compiler::Schema>,
    request: &Request,
    ast: Document,
    options: ValidationOptions,
) -> Result<PreparedOperation, RequestError> {
    let document = ast
        .to_executable_validate_with_options(schema, options)
        .map_err(|error| {
            error
                .errors
                .iter()
                .map(|diagnostic| diagnostic.to_json())
                .collect::<Vec<_>>()
        })?;

    let operation = document
        .operations
        .get(request.operation_name.as_deref())
        .map_err(|error| vec![error.to_graphql_error(&document.sources)])?;
    let operation = operation.clone();

    Ok(PreparedOperation {
        document,
        operation,
    })
}

/// Rejects the selected operation when it is a mutation that `request` does not allow.
pub(crate) fn check_mutations_allowed(
    request: &Request,
    prepared: &PreparedOperation,
) -> Result<(), RequestError> {
    if request.mutations_allowed || prepared.operation.operation_type != OperationType::Mutation {
        return Ok(());
    }
    Err(RequestError {
        errors: vec![GraphQLError::new(
            "Mutation operations are not allowed for this request.",
            prepared.operation.location(),
            &prepared.document.sources,
        )],
        syntax_error: false,
        mutation_not_allowed: true,
    })
}

/// Coerces the request's variables and creates the request's argument work
/// budget from the same limits.
pub(crate) fn coerce_request_variables(
    schema: &Valid<reed_compiler::Schema>,
    request: &Request,
    prepared: PreparedOperation,
    options: &crate::ExecutionOptions,
) -> Result<PreparedRequest, RequestError> {
    let variables = coerce_variable_values_with_limits(
        schema,
        &prepared.operation,
        &request.variables,
        VariableCoercionLimits::default()
            .depth_limit(options.variable_depth_limit)
            .work_limit(options.argument_work_limit),
    )
    .map_err(|error| vec![error.to_graphql_error(&prepared.document.sources)])?;
    let argument_work = crate::execution::ArgumentWork::new(
        options.argument_work_limit,
        options.variable_depth_limit,
        &variables,
    );

    Ok(PreparedRequest {
        document: prepared.document,
        operation: prepared.operation,
        provided_variables: request.variables.clone(),
        variables,
        variable_literals: Default::default(),
        argument_work,
        execution_budget: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutionOptions;
    use reed_compiler::Schema;
    use reed_compiler::response::serde_json_bytes::json;

    const MULTIPLE_OPERATIONS: &str = r#"
        query First {
            first
        }

        query Second {
            second
        }
    "#;

    fn operation_schema() -> Valid<Schema> {
        Schema::parse_and_validate(
            "type Query { first: String second: String }",
            "schema.graphql",
        )
        .unwrap()
    }

    #[test]
    fn syntax_error_is_rejected_during_request_preparation() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();

        let request = Request::new("query {");

        let errors = prepare_request(&schema, &request).unwrap_err();

        assert!(errors.syntax_error);
        assert!(!errors.errors.is_empty());
        assert!(!errors.errors[0].locations.is_empty());
    }

    #[test]
    fn multiple_operations_require_an_operation_name() {
        let schema = operation_schema();
        let request = Request::new(MULTIPLE_OPERATIONS);

        let errors = prepare_request(&schema, &request).unwrap_err();

        assert_eq!(errors.errors.len(), 1);
    }

    #[test]
    fn requested_operation_is_selected() {
        let schema = operation_schema();
        let request = Request::new(MULTIPLE_OPERATIONS).with_operation_name("Second");

        let prepared = prepare_request(&schema, &request).unwrap();

        assert_eq!(prepared.operation.name.as_deref(), Some("Second"));
    }

    #[test]
    fn validation_work_limit_rejects_unselected_operations() {
        let schema = Schema::parse_and_validate(
            "type Query { immediate(value: Int!): Int! }",
            "schema.graphql",
        )
        .unwrap();
        let fields = (0..128)
            .map(|index| format!("f{index}: immediate(value: {index})"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut document = String::from("query Main { immediate(value: 0) }");
        for index in 0..32 {
            document.push_str(&format!(" query Extra{index} {{ ...Shared }}"));
        }
        document.push_str(&format!(" fragment Shared on Query {{ {fields} }}"));

        let request = Request::new(document).with_operation_name("Main");
        let error = prepare_request(&schema, &request).unwrap_err();
        assert!(!error.syntax_error);
        assert_eq!(error.errors.len(), 1);
        assert_eq!(
            error.errors[0].message,
            "executable document requires too much validation work"
        );
        let options = ExecutionOptions::default();
        let ast =
            parse_request(&request, options.token_limit, options.request_error_limit).unwrap();
        let validation = ValidationOptions {
            work_multiplier: 64,
            ..ValidationOptions::default()
        };
        assert!(validate_request(&schema, &request, ast, validation).is_ok());
    }

    #[test]
    fn validation_work_limit_rejects_fragments_expanded_under_many_parents() {
        let schema =
            Schema::parse_and_validate("type Query { hello: String }", "schema.graphql").unwrap();
        // Each parent selects `__typename` next to the spread, so field merging would expand
        // the fragment again for every parent.
        let mut document = String::from("{");
        for index in 0..800 {
            document.push_str(&format!("p{index}:__schema{{__typename...H}}"));
        }
        document.push_str("}fragment H on __Schema{");
        document.push_str(&"__typename ".repeat(3700));
        document.push('}');

        let error = prepare_request(&schema, &Request::new(document)).unwrap_err();
        assert!(!error.syntax_error);
        assert_eq!(error.errors.len(), 1);
        assert_eq!(
            error.errors[0].message,
            "executable document requires too much validation work"
        );
    }

    #[test]
    fn unknown_operation_name_is_rejected() {
        let schema = operation_schema();
        let request = Request::new(MULTIPLE_OPERATIONS).with_operation_name("Missing");

        let errors = prepare_request(&schema, &request).unwrap_err();

        assert_eq!(errors.errors.len(), 1);
    }

    #[test]
    #[allow(deprecated)]
    fn reports_only_an_unambiguously_selected_operation_type() {
        assert_eq!(
            Request::new("query First { first } mutation Second { second }")
                .with_operation_name("Second")
                .operation_type(),
            Some(OperationType::Mutation)
        );
        assert_eq!(
            Request::new("query First { first } query Second { second }").operation_type(),
            None
        );
        assert_eq!(Request::new("query {").operation_type(), None);
    }

    #[test]
    fn missing_required_variable_is_rejected() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .unwrap();

        let request = Request::new(
            r#"
                query Greeting($name: String!) {
                    hello(name: $name)
                }
            "#,
        );

        let errors = prepare_request(&schema, &request).unwrap_err();

        assert_eq!(errors.errors.len(), 1);
        assert!(!errors.errors[0].message.is_empty());
        assert!(!errors.errors[0].locations.is_empty());
        assert!(errors.errors[0].path.is_empty());
    }

    #[test]
    fn variable_values_are_coerced_during_request_preparation() {
        let schema = Schema::parse_and_validate(
            "type Query { greet(names: [String!]!): String! }",
            "schema.graphql",
        )
        .unwrap();

        let variables = json!({
            "names": "셰리"
        })
        .as_object()
        .unwrap()
        .clone();

        let request = Request::new(
            r#"
                query Greeting($names: [String!]!) {
                    greet(names: $names)
                }
            "#,
        )
        .with_variables(variables);

        let prepared = prepare_request(&schema, &request).unwrap();

        assert_eq!(prepared.variables.get("names"), Some(&json!(["셰리"])));
    }
}
