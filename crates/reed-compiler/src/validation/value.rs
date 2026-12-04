use crate::ast;
use crate::coordinate::TypeAttributeCoordinate;
use crate::schema;
use crate::validation::diagnostics::DiagnosticData;
use crate::validation::variable::is_variable_usage_allowed;
use crate::validation::variable::VariableScope;
use crate::validation::DiagnosticList;
use crate::Name;
use crate::Node;

/// The argument or input object field where a value is located, used to check variable
/// usages against the "All Variable Usages Are Allowed" rule.
#[derive(Clone, Copy)]
struct UsageLocation<'a> {
    /// Name of the nearest argument or input object field. List items report the name of
    /// the argument or field that contains the list.
    name: &'a Name,
    /// Whether the argument or input object field declares a default value. Always false for
    /// list items, which cannot declare one.
    has_default: bool,
    /// Whether a variable here must be non-null, as for a `@oneOf` input object field.
    requires_non_null: bool,
}

impl<'a> UsageLocation<'a> {
    fn of(definition: &'a ast::InputValueDefinition) -> Self {
        Self {
            name: &definition.name,
            has_default: definition.default_value.is_some(),
            requires_non_null: false,
        }
    }

    fn list_item(self) -> Self {
        Self {
            has_default: false,
            requires_non_null: false,
            ..self
        }
    }
}

fn unsupported_type(
    diagnostics: &mut DiagnosticList,
    value: &Node<ast::Value>,
    declared_type: &Node<ast::Type>,
) {
    diagnostics.push(
        value.location(),
        DiagnosticData::UnsupportedValueType {
            ty: declared_type.clone(),
            value: value.clone(),
            definition_location: declared_type.location(),
        },
    )
}

pub(crate) fn validate_values(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    definition: &Node<ast::InputValueDefinition>,
    argument: &Node<ast::Argument>,
    var_defs: VariableScope<'_>,
) {
    validate_input_field_uniqueness(diagnostics, &argument.value);
    value_type(
        diagnostics,
        schema,
        &definition.ty,
        &argument.value,
        var_defs,
        Some(UsageLocation::of(definition)),
    );
}

/// Validates a constant value, such as a default value, which cannot reference variables.
pub(crate) fn value_of_correct_type(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    ty: &Node<ast::Type>,
    arg_value: &Node<ast::Value>,
) {
    validate_input_field_uniqueness(diagnostics, arg_value);
    value_type(
        diagnostics,
        schema,
        ty,
        arg_value,
        VariableScope::default(),
        None,
    );
}

fn validate_input_field_uniqueness(diagnostics: &mut DiagnosticList, value: &Node<ast::Value>) {
    match &**value {
        ast::Value::Object(fields) => {
            let mut seen = crate::collections::HashMap::default();
            for (name, value) in fields {
                if let Some(original_definition) = seen.insert(name, name.location()) {
                    diagnostics.push(
                        name.location(),
                        DiagnosticData::UniqueInputValue {
                            name: name.clone(),
                            original_definition,
                            redefined_definition: name.location(),
                        },
                    );
                }
                validate_input_field_uniqueness(diagnostics, value);
            }
        }
        ast::Value::List(items) => {
            for item in items {
                validate_input_field_uniqueness(diagnostics, item);
            }
        }
        _ => {}
    }
}

fn value_type(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    ty: &Node<ast::Type>,
    arg_value: &Node<ast::Value>,
    var_defs: VariableScope<'_>,
    // `None` in constant contexts, where `var_defs` is empty.
    location: Option<UsageLocation<'_>>,
) {
    let Some(type_definition) = schema.types.get(ty.inner_named_type()) else {
        return;
    };

    match &**arg_value {
        // When expected as an input type, only integer input values are
        // accepted. All other input values, including strings with numeric
        // content, must raise a request error indicating an incorrect
        // type. If the integer input value represents a value less than
        // -2^31 or greater than or equal to 2^31, a request error should be
        // raised.
        // When expected as an input type, any string (such as "4") or
        // integer (such as 4 or -4) input value should be coerced to ID
        ast::Value::Int(int) => match &type_definition {
            // Any value is valid for a custom scalar.
            schema::ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {}
            schema::ExtendedType::Scalar(scalar) => match scalar.name.as_str() {
                // Any integer sequence is valid for an ID.
                "ID" => {}
                "Int" => {
                    if int.try_to_i32().is_err() {
                        diagnostics.push(
                            arg_value.location(),
                            DiagnosticData::IntCoercionError {
                                value: int.as_str().to_owned(),
                            },
                        )
                    }
                }
                "Float" => {
                    if int.try_to_f64().is_err() {
                        diagnostics.push(
                            arg_value.location(),
                            DiagnosticData::FloatCoercionError {
                                value: int.as_str().to_owned(),
                            },
                        )
                    }
                }
                _ => unsupported_type(diagnostics, arg_value, ty),
            },
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
        // When expected as an input type, both integer and float input
        // values are accepted. All other input values, including strings
        // with numeric content, must raise a request error indicating an
        // incorrect type.
        ast::Value::Float(float) => match &type_definition {
            // Any value is valid for a custom scalar.
            schema::ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {}
            schema::ExtendedType::Scalar(scalar) if scalar.name == "Float" => {
                if float.try_to_f64().is_err() {
                    diagnostics.push(
                        arg_value.location(),
                        DiagnosticData::FloatCoercionError {
                            value: float.as_str().to_owned(),
                        },
                    )
                }
            }
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
        // When expected as an input type, only valid Unicode string input
        // values are accepted. All other input values must raise a request
        // error indicating an incorrect type.
        // When expected as an input type, any string (such as "4") or
        // integer (such as 4 or -4) input value should be coerced to ID
        ast::Value::String(_) => match &type_definition {
            schema::ExtendedType::Scalar(scalar) => {
                // specifically return diagnostics for ints, floats, and
                // booleans.
                // string, ids and custom scalars are ok, and
                // don't need a diagnostic.
                if scalar.is_built_in() && !matches!(scalar.name.as_str(), "String" | "ID") {
                    unsupported_type(diagnostics, arg_value, ty);
                }
            }
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
        // When expected as an input type, only boolean input values are
        // accepted. All other input values must raise a request error
        // indicating an incorrect type.
        ast::Value::Boolean(_) => match &type_definition {
            schema::ExtendedType::Scalar(scalar) => {
                if scalar.is_built_in() && scalar.name.as_str() != "Boolean" {
                    unsupported_type(diagnostics, arg_value, ty);
                }
            }
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
        ast::Value::Null => {
            if ty.is_non_null() {
                unsupported_type(diagnostics, arg_value, ty);
            }
        }
        ast::Value::Variable(var_name) => {
            if let Some(var_def) = var_defs.get(var_name) {
                match &type_definition {
                    schema::ExtendedType::Scalar(_)
                    | schema::ExtendedType::Enum(_)
                    | schema::ExtendedType::InputObject(_) => {
                        // Variables are only in scope where a location is known.
                        if let Some(location) = location {
                            // A `@oneOf` field accepts only a non-null variable, whatever its
                            // default value.
                            let (position_type, allowed) = if location.requires_non_null {
                                let position_type = ty.as_ref().clone().non_null();
                                let allowed = var_def.ty.is_non_null()
                                    && is_variable_usage_allowed(var_def, &position_type, false);
                                (position_type, allowed)
                            } else {
                                let position_type = ty.as_ref().clone();
                                let allowed = is_variable_usage_allowed(
                                    var_def,
                                    &position_type,
                                    location.has_default,
                                );
                                (position_type, allowed)
                            };
                            if !allowed {
                                diagnostics.push(
                                    arg_value.location(),
                                    DiagnosticData::DisallowedVariableUsage {
                                        variable: var_def.name.clone(),
                                        variable_type: (*var_def.ty).clone(),
                                        variable_location: var_def.location(),
                                        position: location.name.clone(),
                                        position_type,
                                        position_location: arg_value.location(),
                                    },
                                );
                            }
                        }
                    }
                    _ => unsupported_type(diagnostics, arg_value, ty),
                }
            } else {
                diagnostics.push(
                    arg_value.location(),
                    DiagnosticData::UndefinedVariable {
                        name: var_name.clone(),
                    },
                );
            }
        }
        ast::Value::Enum(value) => match &type_definition {
            schema::ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {
                // Accept enum values as input for custom scalars
            }
            schema::ExtendedType::Enum(enum_) => {
                if !enum_.values.contains_key(value) {
                    diagnostics.push(
                        value.location(),
                        DiagnosticData::UndefinedEnumValue {
                            value: value.clone(),
                            definition: enum_.name.clone(),
                            definition_location: enum_.location(),
                        },
                    );
                }
            }
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
        // When expected as an input, list values are accepted only when
        // each item in the list can be accepted by the list’s item type.
        //
        // If the value passed as an input to a list type is not a list and
        // not the null value, then the result of input coercion is a list
        // of size one, where the single item value is the result of input
        // coercion for the list’s item type on the provided value (note
        // this may apply recursively for nested lists).
        ast::Value::List(li) => {
            let accepts_list = ty.is_list()
                // A named type can still accept a list if it is a custom scalar.
                || matches!(type_definition, schema::ExtendedType::Scalar(scalar) if !scalar.is_built_in());
            if !accepts_list {
                unsupported_type(diagnostics, arg_value, ty)
            } else {
                let item_type = ty.same_location(ty.item_type().clone());
                if type_definition.is_input_type() {
                    for v in li {
                        value_type(
                            diagnostics,
                            schema,
                            &item_type,
                            v,
                            var_defs,
                            location.map(UsageLocation::list_item),
                        );
                    }
                } else {
                    unsupported_type(diagnostics, arg_value, &item_type);
                }
            }
        }
        ast::Value::Object(obj) => match &type_definition {
            schema::ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {}
            schema::ExtendedType::InputObject(input_obj) => {
                let is_one_of = input_obj.directives.has("oneOf");
                if is_one_of && (obj.len() != 1 || obj.iter().any(|(_, value)| value.is_null())) {
                    diagnostics.push(
                        arg_value.location(),
                        DiagnosticData::InvalidOneOfSelection {
                            name: input_obj.name.clone(),
                        },
                    );
                }

                let undefined_field = obj
                    .iter()
                    .find(|(name, ..)| !input_obj.fields.contains_key(name));

                // Add a diagnostic if a value does not exist on the input
                // object type
                if let Some((name, value)) = undefined_field {
                    diagnostics.push(
                        value.location(),
                        DiagnosticData::UndefinedInputValue {
                            value: name.clone(),
                            definition: input_obj.name.clone(),
                            definition_location: input_obj.location(),
                        },
                    );
                }

                // Index the supplied fields once so each schema field is looked up in
                // constant time. With duplicate keys, which 5.6.3 reports separately, the
                // first value is validated and the field counts as null if any occurrence
                // is null.
                let mut supplied =
                    crate::collections::HashMap::<&str, (&Node<ast::Value>, bool)>::default();
                for (name, value) in obj {
                    supplied.entry(name.as_str()).or_insert((value, false)).1 |= value.is_null();
                }

                input_obj.fields.iter().for_each(|(input_name, f)| {
                    let ty = &f.ty;
                    let used_val = supplied.get(input_name.as_str());
                    let is_missing = used_val.is_none();
                    let is_null = used_val.is_some_and(|(_, is_null)| *is_null);

                    // If the input object field type is non_null, and no
                    // default value is provided, or if the value provided
                    // is null or missing entirely, an error should be
                    // raised.
                    if (ty.is_non_null() && f.default_value.is_none()) && (is_missing || is_null) {
                        diagnostics.push(
                            arg_value.location(),
                            DiagnosticData::RequiredField {
                                name: input_name.clone(),
                                coordinate: TypeAttributeCoordinate {
                                    ty: input_obj.name.clone(),
                                    attribute: input_name.clone(),
                                },
                                expected_type: ty.clone(),
                                definition_location: f.location(),
                            },
                        );
                    }

                    if let Some((v, _)) = used_val {
                        let field_location = location.map(|_| UsageLocation {
                            requires_non_null: is_one_of,
                            ..UsageLocation::of(f)
                        });
                        value_type(diagnostics, schema, ty, v, var_defs, field_location);
                    }
                })
            }
            _ => unsupported_type(diagnostics, arg_value, ty),
        },
    }
}
