use crate::ast::Type;
use crate::ast::Value;
use crate::collections::HashMap;
use crate::executable::Field;
use crate::executable::Operation;
use crate::parser::SourceMap;
use crate::parser::SourceSpan;
use crate::request::input_work;
use crate::request::VariableCoercionLimits;
use crate::resolvers::execution::ExecutionContext;
use crate::resolvers::execution::LinkedPath;
use crate::resolvers::execution::PropagateNull;
use crate::response::GraphQLError;
use crate::response::JsonMap;
use crate::response::JsonValue;
use crate::schema::ExtendedType;
use crate::schema::FieldDefinition;
use crate::validation::SuspectedValidationBug;
use crate::validation::Valid;
use crate::Node;
use crate::Schema;

#[derive(Debug, Clone)]
pub(crate) enum InputCoercionError {
    SuspectedValidationBug(SuspectedValidationBug),
    // TODO: split into more structured variants?
    ValueError {
        message: String,
        location: Option<SourceSpan>,
    },
    /// Raised inside variable coercion and replaced by a `ValueError` naming the variable.
    LimitExceeded(CoercionLimit),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum CoercionLimit {
    Depth,
    Work,
}

impl CoercionLimit {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Depth => "input value is nested too deeply",
            Self::Work => "input value exceeds the work limit",
        }
    }
}

/// Work and depth budget shared by every variable of one request.
///
/// Every coerced value node is charged when it is built, using the weights in
/// [`input_work`], so the total charged for a value equals [`input_work::value`] of it.
struct CoercionBudget {
    limits: VariableCoercionLimits,
    work: usize,
}

impl CoercionBudget {
    fn charge(&mut self, work: usize) -> Result<(), InputCoercionError> {
        match self.work.checked_add(work) {
            Some(total) if total <= self.limits.work_limit => {
                self.work = total;
                Ok(())
            }
            _ => Err(InputCoercionError::LimitExceeded(CoercionLimit::Work)),
        }
    }

    /// Charges an array or object nested inside `depth` enclosing arrays and objects.
    fn enter_container(&mut self, depth: usize) -> Result<(), InputCoercionError> {
        if depth >= self.limits.depth_limit {
            return Err(InputCoercionError::LimitExceeded(CoercionLimit::Depth));
        }
        self.charge(input_work::CONTAINER)
    }

    /// Charges a scalar or enum value built by coercion.
    fn leaf(&mut self, value: JsonValue) -> Result<JsonValue, InputCoercionError> {
        self.charge(input_work::node(&value))?;
        Ok(value)
    }

    /// Charges a value copied whole, such as a custom scalar value, nested inside
    /// `depth` enclosing arrays and objects.
    fn copied(&mut self, value: &JsonValue, depth: usize) -> Result<JsonValue, InputCoercionError> {
        if depth.saturating_add(input_work::depth(value)) > self.limits.depth_limit {
            return Err(InputCoercionError::LimitExceeded(CoercionLimit::Depth));
        }
        self.charge(input_work::value(value))?;
        Ok(value.clone())
    }
}

// Documented in `src/request.rs`
pub(crate) fn coerce_variable_values(
    schema: &Valid<Schema>,
    operation: &Operation,
    values: &JsonMap,
    limits: VariableCoercionLimits,
) -> Result<Valid<JsonMap>, InputCoercionError> {
    let depth_limit = limits.depth_limit;
    let mut budget = CoercionBudget { limits, work: 0 };
    let mut coerced_values = JsonMap::new();
    for variable_def in &operation.variables {
        let name = variable_def.name.as_str();
        let limit_error = |error| match error {
            InputCoercionError::LimitExceeded(CoercionLimit::Depth) => {
                InputCoercionError::ValueError {
                    message: format!(
                        "value of variable {name} is nested more than {depth_limit} levels deep"
                    ),
                    location: variable_def.location(),
                }
            }
            InputCoercionError::LimitExceeded(CoercionLimit::Work) => {
                InputCoercionError::ValueError {
                    message: format!(
                        "variable values exceed the work limit of {} at variable {name}",
                        limits.work_limit
                    ),
                    location: variable_def.location(),
                }
            }
            error => error,
        };
        if let Some((key, value)) = values.get_key_value(name) {
            if exceeds_depth(value, depth_limit) {
                return Err(InputCoercionError::ValueError {
                    message: format!(
                        "value of variable {name} is nested more than {depth_limit} levels deep"
                    ),
                    location: variable_def.location(),
                });
            }
            let value = coerce_variable_value(
                schema,
                &format_args!("variable {name}"),
                &variable_def.ty,
                value,
                false,
                &mut budget,
                0,
            )
            .map_err(limit_error)?;
            coerced_values.insert(key.clone(), value);
        } else if let Some(default) = &variable_def.default_value {
            let value = graphql_value_to_json(
                schema,
                &variable_def.ty,
                &format_args!("default value of variable {name}"),
                default,
            )?;
            let value = coerce_variable_value(
                schema,
                &format_args!("default value of variable {name}"),
                &variable_def.ty,
                &value,
                true,
                &mut budget,
                0,
            )
            .map_err(limit_error)?;
            coerced_values.insert(name, value);
        } else if variable_def.ty.is_non_null() {
            return Err(InputCoercionError::ValueError {
                message: format!("missing value for non-null variable '{name}'"),
                location: variable_def.location(),
            });
        } else {
            // Nullable variable with no provided value nor explicit default.
            // Spec says nothing for this case, but for the similar case in input objects:
            //
            // > there is a semantic difference between the explicitly provided value null
            // > versus having not provided a value
        }
    }
    Ok(Valid(coerced_values))
}

/// Returns whether `value` nests more than `limit` arrays and objects.
///
/// Each array or object counts one level; scalars and null count none. The walk uses an
/// explicit stack so that checking a deep value cannot itself exhaust the call stack.
fn exceeds_depth(value: &JsonValue, limit: usize) -> bool {
    let mut pending = vec![(value, 1_usize)];
    while let Some((value, depth)) = pending.pop() {
        match value {
            JsonValue::Array(_) | JsonValue::Object(_) if depth > limit => return true,
            JsonValue::Array(items) => pending.extend(items.iter().map(|item| (item, depth + 1))),
            JsonValue::Object(object) => {
                pending.extend(object.values().map(|field| (field, depth + 1)))
            }
            _ => {}
        }
    }
    false
}

fn coerce_variable_value(
    schema: &Valid<Schema>,
    description: &std::fmt::Arguments<'_>,
    ty: &Type,
    value: &JsonValue,
    is_default: bool,
    budget: &mut CoercionBudget,
    depth: usize,
) -> Result<JsonValue, InputCoercionError> {
    if value.is_null() {
        if ty.is_non_null() {
            return Err(InputCoercionError::ValueError {
                message: format!("null value for {description} of non-null type {ty}"),
                location: None,
            });
        } else {
            return budget.leaf(JsonValue::Null);
        }
    }
    let ty_name = match ty {
        Type::List(inner) | Type::NonNullList(inner) => {
            // https://spec.graphql.org/October2021/#sec-List.Input-Coercion
            budget.enter_container(depth)?;
            return value
                .as_array()
                .map(Vec::as_slice)
                // If not an array, treat the value as an array of size one:
                .unwrap_or(std::slice::from_ref(value))
                .iter()
                .map(|item| {
                    coerce_variable_value(
                        schema,
                        description,
                        inner,
                        item,
                        is_default,
                        budget,
                        depth + 1,
                    )
                })
                .collect();
        }
        Type::Named(ty_name) | Type::NonNullNamed(ty_name) => ty_name,
    };
    let Some(ty_def) = schema.types.get(ty_name) else {
        Err(SuspectedValidationBug {
            message: format!("undefined type {ty_name} for {description}"),
            location: ty_name.location(),
        })?
    };
    match ty_def {
        ExtendedType::Object(_) | ExtendedType::Interface(_) | ExtendedType::Union(_) => {
            Err(SuspectedValidationBug {
                message: format!("non-input type {ty_name} for {description}."),
                location: ty_name.location(),
            })?
        }
        // Default literals have already passed schema/document validation. Preserve
        // their scalar representation instead of imposing JSON variable limits.
        ExtendedType::Scalar(_) if is_default => return budget.copied(value, depth),
        ExtendedType::Scalar(_) => match ty_name.as_str() {
            "Int" => {
                // https://spec.graphql.org/October2021/#sec-Int.Input-Coercion
                let integer = value.as_i64().or_else(|| {
                    value
                        .as_f64()
                        .filter(|number| {
                            number.fract() == 0.0
                                && *number >= i32::MIN as f64
                                && *number <= i32::MAX as f64
                        })
                        .map(|number| number as i64)
                });
                if let Some(integer) = integer.filter(|integer| i32::try_from(*integer).is_ok()) {
                    return budget.leaf(JsonValue::from(integer));
                }
            }
            "Float" => {
                // https://spec.graphql.org/October2021/#sec-Float.Input-Coercion
                // Any JSON number, integer or float, rounds to the nearest double. Only a
                // value that does not fit a finite double is rejected.
                if value.as_f64().is_some_and(f64::is_finite) {
                    return budget.leaf(value.clone());
                }
            }
            "String" => {
                // https://spec.graphql.org/October2021/#sec-String.Input-Coercion
                if value.is_string() {
                    return budget.leaf(value.clone());
                }
            }
            "Boolean" => {
                // https://spec.graphql.org/October2021/#sec-Boolean.Input-Coercion
                if value.is_boolean() {
                    return budget.leaf(value.clone());
                }
            }
            "ID" => {
                // https://spec.graphql.org/October2021/#sec-ID.Input-Coercion
                if value.is_string() || value.is_i64() || value.is_u64() {
                    return budget.leaf(value.clone());
                }
                if let Some(number) = value.as_f64().filter(|number| number.fract() == 0.0) {
                    return budget.leaf(JsonValue::from(format!("{number:.0}")));
                }
            }
            _ => {
                // Custom scalar
                // TODO: have a hook for coercion of custom scalars?
                return budget.copied(value, depth);
            }
        },
        ExtendedType::Enum(ty_def) => {
            // https://spec.graphql.org/October2021/#sec-Enums.Input-Coercion
            if let Some(str) = value.as_str() {
                if ty_def.values.keys().any(|value_name| value_name == str) {
                    return budget.leaf(value.clone());
                }
            }
        }
        ExtendedType::InputObject(ty_def) => {
            // https://spec.graphql.org/October2021/#sec-Input-Objects.Input-Coercion
            if let Some(object) = value.as_object() {
                if let Some(key) = object
                    .keys()
                    .find(|key| !ty_def.fields.contains_key(key.as_str()))
                {
                    return Err(InputCoercionError::ValueError {
                        message: format!(
                            "Input object has key {} not in type {ty_name}",
                            key.as_str()
                        ),
                        location: None,
                    });
                }
                let is_one_of = ty_def.directives.has("oneOf");
                if is_one_of && (object.len() != 1 || object.values().any(JsonValue::is_null)) {
                    return Err(InputCoercionError::ValueError {
                        message: format!(
                            "OneOf input object {ty_name} for {description} must contain exactly one non-null field"
                        ),
                        location: None,
                    });
                }
                budget.enter_container(depth)?;
                // Charge every supplied field before allocating its placeholder; fields
                // filled in from defaults are charged as they are added below.
                budget.charge(input_work::OBJECT_FIELD.saturating_mul(object.len()))?;
                // Coerce each supplied value once into a new object. Placeholders keep the
                // supplied key order; copying the whole object here would copy every
                // descendant again at each level of a recursive input type.
                let mut coerced: JsonMap = object
                    .keys()
                    .map(|key| (key.clone(), JsonValue::Null))
                    .collect();
                for (field_name, field_def) in &ty_def.fields {
                    if let Some(field_value) = object.get(field_name.as_str()) {
                        let value = coerce_variable_value(
                            schema,
                            &format_args!("input field {ty_name}.{field_name}"),
                            &field_def.ty,
                            field_value,
                            is_default,
                            budget,
                            depth + 1,
                        )?;
                        coerced.insert(field_name.as_str(), value);
                    } else if let Some(default) = &field_def.default_value {
                        budget.charge(input_work::OBJECT_FIELD)?;
                        let default = graphql_value_to_json(
                            schema,
                            &field_def.ty,
                            &format_args!("input field {ty_name}.{field_name}"),
                            default,
                        )?;
                        let default = coerce_variable_value(
                            schema,
                            &format_args!("input field {ty_name}.{field_name}"),
                            &field_def.ty,
                            &default,
                            true,
                            budget,
                            depth + 1,
                        )?;
                        coerced.insert(field_name.as_str(), default);
                    } else if field_def.ty.is_non_null() {
                        return Err(InputCoercionError::ValueError {
                            message: format!("Missing value for non-null input object field {ty_name}.{field_name}"),
                            location: None,
                        });
                    } else {
                        // Field not required
                    }
                }
                if is_one_of && coerced.values().any(JsonValue::is_null) {
                    return Err(InputCoercionError::ValueError {
                        message: format!(
                            "OneOf input object {ty_name} for {description} must have a non-null coerced field"
                        ),
                        location: None,
                    });
                }
                return Ok(coerced.into());
            }
        }
    }
    Err(InputCoercionError::ValueError {
        message: format!("could not coerce {description}: {value} to type {ty_name}"),
        location: None,
    })
}

fn graphql_value_to_json(
    schema: &Schema,
    ty: &Type,
    description: &std::fmt::Arguments<'_>,
    value: &Node<Value>,
) -> Result<JsonValue, InputCoercionError> {
    match value.as_ref() {
        Value::Null => Ok(JsonValue::Null),
        Value::Variable(_) => {
            // TODO: separate `ContValue` enum without this variant?
            Err(InputCoercionError::SuspectedValidationBug(
                SuspectedValidationBug {
                    message: format!("variable in default value of {description}."),
                    location: value.location(),
                },
            ))
        }
        Value::Enum(value) => Ok(value.as_str().into()),
        Value::String(value) => Ok(value.as_str().into()),
        Value::Boolean(value) => Ok((*value).into()),
        Value::Int(i) if ty.inner_named_type().as_str() == "ID" => Ok(i.as_str().into()),
        // Rely on `serde_json::Number`’s own parser to use whatever precision it supports
        Value::Int(i) => Ok(JsonValue::Number(i.as_str().parse().map_err(|_| {
            InputCoercionError::ValueError {
                message: format!("int value overflow in {description}"),
                location: value.location(),
            }
        })?)),
        Value::Float(f) => Ok(JsonValue::Number(f.as_str().parse().map_err(|_| {
            InputCoercionError::ValueError {
                message: format!("float value overflow in {description}"),
                location: value.location(),
            }
        })?)),
        Value::List(value) => {
            let item_type = match ty {
                Type::List(item) | Type::NonNullList(item) => item.as_ref(),
                _ => ty,
            };
            value
                .iter()
                .map(|value| graphql_value_to_json(schema, item_type, description, value))
                .collect()
        }
        Value::Object(value) => {
            let input = schema.get_input_object(ty.inner_named_type().as_str());
            value
                .iter()
                .map(|(key, value)| {
                    let field_type = input
                        .and_then(|input| input.fields.get(key))
                        .map_or(ty, |field| field.ty.as_ref());
                    Ok((
                        key.as_str(),
                        graphql_value_to_json(schema, field_type, description, value)?,
                    ))
                })
                .collect()
        }
    }
}

/// <https://spec.graphql.org/October2021/#sec-Coercing-Field-Arguments>
pub(crate) fn coerce_argument_values(
    ctx: &mut ExecutionContext<'_>,
    path: LinkedPath<'_>,
    field_def: &FieldDefinition,
    field: &Field,
) -> Result<JsonMap, PropagateNull> {
    let mut coerced_values = JsonMap::new();
    for arg_def in &field_def.arguments {
        let arg_name = &arg_def.name;
        if let Some(arg) = field.arguments.iter().find(|arg| arg.name == *arg_name) {
            if let Value::Variable(var_name) = arg.value.as_ref() {
                if let Some(var_value) = ctx.variable_values.get(var_name.as_str()) {
                    if var_value.is_null() && arg_def.ty.is_non_null() {
                        ctx.errors.push(GraphQLError::field_error(
                            format!("null value for non-nullable argument {arg_name}"),
                            path,
                            arg_def.location(),
                            &ctx.document.sources,
                        ));
                        return Err(PropagateNull);
                    } else {
                        coerced_values.insert(arg_name.as_str(), var_value.clone());
                        continue;
                    }
                }
            } else if arg.value.is_null() && arg_def.ty.is_non_null() {
                ctx.errors.push(GraphQLError::field_error(
                    format!("null value for non-nullable argument {arg_name}"),
                    path,
                    arg_def.location(),
                    &ctx.document.sources,
                ));
                return Err(PropagateNull);
            } else {
                let coerced_value = coerce_argument_value(
                    ctx,
                    path,
                    &format_args!("argument {arg_name}"),
                    &arg_def.ty,
                    &arg.value,
                )?;
                coerced_values.insert(arg_name.as_str(), coerced_value);
                continue;
            }
        }
        if let Some(default) = &arg_def.default_value {
            let value = graphql_value_to_json(
                ctx.schema,
                &arg_def.ty,
                &format_args!("argument {arg_name}"),
                default,
            )
            .map_err(|err| {
                ctx.errors
                    .push(err.into_field_error(path, &ctx.document.sources));
                PropagateNull
            })?;
            coerced_values.insert(arg_def.name.as_str(), value);
            continue;
        }
        if arg_def.ty.is_non_null() {
            ctx.errors.push(GraphQLError::field_error(
                format!("missing value for required argument {arg_name}"),
                path,
                arg_def.location(),
                &ctx.document.sources,
            ));
            return Err(PropagateNull);
        }
    }
    Ok(coerced_values)
}

fn coerce_argument_value(
    ctx: &mut ExecutionContext<'_>,
    path: LinkedPath<'_>,
    description: &std::fmt::Arguments<'_>,
    ty: &Type,
    value: &Node<Value>,
) -> Result<JsonValue, PropagateNull> {
    if value.is_null() {
        if ty.is_non_null() {
            ctx.errors.push(GraphQLError::field_error(
                format!("null value for non-null {description}"),
                path,
                value.location(),
                &ctx.document.sources,
            ));
            return Err(PropagateNull);
        } else {
            return Ok(JsonValue::Null);
        }
    }
    if let Some(var_name) = value.as_variable() {
        if let Some(var_value) = ctx.variable_values.get(var_name.as_str()) {
            if var_value.is_null() && ty.is_non_null() {
                ctx.errors.push(GraphQLError::field_error(
                    format!("null variable value for non-null {description}"),
                    path,
                    value.location(),
                    &ctx.document.sources,
                ));
                return Err(PropagateNull);
            } else {
                return Ok(var_value.clone());
            }
        } else if ty.is_non_null() {
            ctx.errors.push(GraphQLError::field_error(
                format!("missing variable for non-null {description}"),
                path,
                value.location(),
                &ctx.document.sources,
            ));
            return Err(PropagateNull);
        } else {
            return Ok(JsonValue::Null);
        }
    }
    let ty_name = match ty {
        Type::List(inner_ty) | Type::NonNullList(inner_ty) => {
            // https://spec.graphql.org/October2021/#sec-List.Input-Coercion
            return value
                .as_list()
                // If not an array, treat the value as an array of size one:
                .unwrap_or(std::slice::from_ref(value))
                .iter()
                .map(|item| coerce_argument_value(ctx, path, description, inner_ty, item))
                .collect();
        }
        Type::Named(ty_name) | Type::NonNullNamed(ty_name) => ty_name,
    };
    let Some(ty_def) = ctx.schema.types.get(ty_name) else {
        ctx.errors.push(
            SuspectedValidationBug {
                message: format!("undefined type {ty_name} for {description}"),
                location: value.location(),
            }
            .into_field_error(&ctx.document.sources, path),
        );
        return Err(PropagateNull);
    };
    match ty_def {
        ExtendedType::InputObject(ty_def) => {
            // https://spec.graphql.org/October2021/#sec-Input-Objects.Input-Coercion
            if let Some(object) = value.as_object() {
                if let Some((key, _value)) = object
                    .iter()
                    .find(|(key, _value)| !ty_def.fields.contains_key(key))
                {
                    ctx.errors.push(GraphQLError::field_error(
                        format!("input object has key {key} not in type {ty_name}",),
                        path,
                        value.location(),
                        &ctx.document.sources,
                    ));
                    return Err(PropagateNull);
                }
                #[allow(clippy::map_identity)] // `map` converts `&(k, v)` to `(&k, &v)`
                let object: HashMap<_, _> = object.iter().map(|(k, v)| (k, v)).collect();
                let mut coerced_object = JsonMap::new();
                for (field_name, field_def) in &ty_def.fields {
                    if let Some(field_value) = object.get(field_name) {
                        let coerced_value = coerce_argument_value(
                            ctx,
                            path,
                            &format_args!("input field {ty_name}.{field_name}"),
                            &field_def.ty,
                            field_value,
                        )?;
                        coerced_object.insert(field_name.as_str(), coerced_value);
                    } else if let Some(default) = &field_def.default_value {
                        let default = graphql_value_to_json(
                            ctx.schema,
                            &field_def.ty,
                            &format_args!("input field {ty_name}.{field_name}"),
                            default,
                        )
                        .map_err(|err| {
                            ctx.errors
                                .push(err.into_field_error(path, &ctx.document.sources));
                            PropagateNull
                        })?;
                        coerced_object.insert(field_name.as_str(), default);
                    } else if field_def.ty.is_non_null() {
                        ctx.errors.push(GraphQLError::field_error(
                            format!(
                                "Missing value for non-null input object field {ty_name}.{field_name}"
                            ),
                            path,
                            value.location(),
                            &ctx.document.sources,
                        ));
                        return Err(PropagateNull);
                    } else {
                        // Field not required
                    }
                }
                return Ok(coerced_object.into());
            }
        }
        _ => {
            // For scalar and enums, rely and validation and just convert between Rust types
            return graphql_value_to_json(ctx.schema, ty, description, value).map_err(|err| {
                ctx.errors
                    .push(err.into_field_error(path, &ctx.document.sources));
                PropagateNull
            });
        }
    }
    ctx.errors.push(GraphQLError::field_error(
        format!("could not coerce {description}: {value} to type {ty_name}"),
        path,
        value.location(),
        &ctx.document.sources,
    ));
    Err(PropagateNull)
}

impl From<SuspectedValidationBug> for InputCoercionError {
    fn from(value: SuspectedValidationBug) -> Self {
        Self::SuspectedValidationBug(value)
    }
}

impl InputCoercionError {
    pub(crate) fn into_field_error(
        self,
        path: LinkedPath<'_>,
        sources: &SourceMap,
    ) -> GraphQLError {
        match self {
            Self::SuspectedValidationBug(s) => s.into_field_error(sources, path),
            Self::ValueError { message, location } => {
                GraphQLError::field_error(message, path, location, sources)
            }
            Self::LimitExceeded(limit) => {
                GraphQLError::field_error(limit.message(), path, None, sources)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::Valid;
    use crate::ExecutableDocument;
    use crate::Schema;

    /// The maximum integer safely representable as an IEEE 754 double-precision float.
    const MAX_SAFE_INT: i64 = (1_i64 << 53) - 1;

    fn schema_and_doc_with_float_arg() -> (Valid<Schema>, Valid<ExecutableDocument>) {
        let schema = Schema::parse_and_validate(
            r#"
                type Query {
                    foo(bar: Float!): Float!
                }
            "#,
            "sdl",
        )
        .unwrap();
        let doc = ExecutableDocument::parse_and_validate(
            &schema,
            "query ($bar: Float!) { foo(bar: $bar) }",
            "op.graphql",
        )
        .unwrap();
        (schema, doc)
    }

    #[test]
    fn coerces_float_to_float() {
        let float_beyond_integer_max = (MAX_SAFE_INT as f64) + 0.5;
        let variables = serde_json_bytes::json!({ "bar": float_beyond_integer_max });
        let (schema, doc) = schema_and_doc_with_float_arg();

        // When a float greater than MAX_SAFE_INT is provided, it should be accepted as a float.
        let _ = coerce_variable_values(
            &schema,
            doc.operations.anonymous.as_ref().unwrap(),
            variables.as_object().unwrap(),
            VariableCoercionLimits::default(),
        )
        .unwrap();
    }

    #[test]
    fn coerces_int_to_float() {
        let variables = serde_json_bytes::json!({ "bar": 14 });
        let (schema, doc) = schema_and_doc_with_float_arg();

        // When an integer within the safe bounds is provided, it should be accepted as a float.
        let _ = coerce_variable_values(
            &schema,
            doc.operations.anonymous.as_ref().unwrap(),
            variables.as_object().unwrap(),
            VariableCoercionLimits::default(),
        )
        .unwrap();
    }

    #[test]
    fn coerces_int_to_float_beyond_safe_integer_range() {
        let variables = serde_json_bytes::json!({ "bar": i64::MAX });
        let (schema, doc) = schema_and_doc_with_float_arg();

        // An integer beyond 2^53 - 1 rounds to the nearest double, so it is accepted.
        let _ = coerce_variable_values(
            &schema,
            doc.operations.anonymous.as_ref().unwrap(),
            variables.as_object().unwrap(),
            VariableCoercionLimits::default(),
        )
        .unwrap();
    }

    #[test]
    fn fails_to_numeric_string_to_float() {
        let variables = serde_json_bytes::json!({ "bar": "14" });
        let (schema, doc) = schema_and_doc_with_float_arg();

        // Strings (even numeric ones) should not be coerced to Float in input positions.
        let _ = coerce_variable_values(
            &schema,
            doc.operations.anonymous.as_ref().unwrap(),
            variables.as_object().unwrap(),
            VariableCoercionLimits::default(),
        )
        .unwrap_err();
    }

    #[test]
    fn non_finite_floats_become_null_and_fail_the_non_null_variable_check() {
        use serde::{de::IntoDeserializer, Deserialize};

        let (schema, doc) = schema_and_doc_with_float_arg();
        for number in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            // `JsonValue` has no non-finite representation: both conversion and
            // deserialization store null, so coercion sees a null for `Float!`.
            let deserializer: serde::de::value::F64Deserializer<serde::de::value::Error> =
                number.into_deserializer();
            let deserialized = JsonValue::deserialize(deserializer).unwrap();
            assert!(
                deserialized.is_null(),
                "{number} deserialized to {deserialized}"
            );
            let variables = serde_json_bytes::json!({ "bar": number });
            assert!(
                variables["bar"].is_null(),
                "{number} converted to {variables}"
            );

            let error = coerce_variable_values(
                &schema,
                doc.operations.anonymous.as_ref().unwrap(),
                variables.as_object().unwrap(),
                VariableCoercionLimits::default(),
            )
            .unwrap_err();
            let InputCoercionError::ValueError { message, .. } = error else {
                panic!("unexpected error for {number}: {error:?}");
            };
            assert_eq!(
                message, "null value for variable bar of non-null type Float!",
                "{number}"
            );
        }
        // JSON text cannot spell a non-finite number, and an overflowing one is a
        // parse error, so request variables never carry one either.
        for text in ["1e400", "-1e400", "Infinity", "NaN"] {
            serde_json::from_str::<JsonMap>(&format!("{{\"bar\":{text}}}")).unwrap_err();
        }
    }

    fn recursive_input() -> (Valid<Schema>, Valid<ExecutableDocument>) {
        let schema = Schema::parse_and_validate(
            r#"
                scalar JSON
                input Node { next: Node payload: JSON }
                type Query { visit(node: Node): Int }
            "#,
            "sdl",
        )
        .unwrap();
        let doc = ExecutableDocument::parse_and_validate(
            &schema,
            "query ($node: Node) { visit(node: $node) }",
            "op.graphql",
        )
        .unwrap();
        (schema, doc)
    }

    /// `{"next": {"next": ... null}}` with `levels` objects.
    fn chain(levels: usize) -> JsonMap {
        let mut value = JsonValue::Null;
        for _ in 0..levels {
            value = serde_json_bytes::json!({ "next": value });
        }
        serde_json_bytes::json!({ "node": value })
            .as_object()
            .unwrap()
            .clone()
    }

    #[test]
    fn variable_depth_limit_admits_the_limit_and_rejects_one_more() {
        let (schema, doc) = recursive_input();
        let operation = doc.operations.anonymous.as_ref().unwrap();

        coerce_variable_values(
            &schema,
            operation,
            &chain(4),
            VariableCoercionLimits::default().depth_limit(4),
        )
        .unwrap();
        let error = coerce_variable_values(
            &schema,
            operation,
            &chain(5),
            VariableCoercionLimits::default().depth_limit(4),
        )
        .unwrap_err();
        let InputCoercionError::ValueError { message, location } = error else {
            panic!("expected a value error, got {error:?}");
        };
        assert_eq!(
            message,
            "value of variable node is nested more than 4 levels deep"
        );
        assert!(location.is_some());
    }

    #[test]
    fn variable_depth_limit_counts_custom_scalar_values() {
        let (schema, doc) = recursive_input();
        let operation = doc.operations.anonymous.as_ref().unwrap();
        let variables = serde_json_bytes::json!({ "node": { "payload": [[[1]]] } });
        let variables = variables.as_object().unwrap();

        coerce_variable_values(
            &schema,
            operation,
            variables,
            VariableCoercionLimits::default().depth_limit(4),
        )
        .unwrap();
        coerce_variable_values(
            &schema,
            operation,
            variables,
            VariableCoercionLimits::default().depth_limit(3),
        )
        .unwrap_err();
    }
}
