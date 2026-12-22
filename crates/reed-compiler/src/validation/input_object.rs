use crate::ast;
use crate::collections::HashMap;
use crate::schema::validation::BuiltInScalars;
use crate::schema::ExtendedType;
use crate::schema::InputObjectType;
use crate::validation::diagnostics::DiagnosticData;
use crate::validation::CycleError;
use crate::validation::DiagnosticList;
use crate::validation::RecursionGuard;
use crate::validation::RecursionLimitError;
use crate::validation::RecursionStack;
use crate::validation::DEFAULT_RECURSION_LIMIT;
use crate::Name;
use crate::Node;
use std::collections::VecDeque;

/// Returns the input object a field requires a value of before its parent can be finite.
///
/// A non-null field of an ordinary input object requires a value. Every field of a OneOf input
/// object is an alternative that, when chosen, requires a value. List types and nullable fields
/// of ordinary input objects accept a finite value (an empty list or null), so they never
/// require one, nor does a field whose type is not an input object.
fn required_input_object<'s>(
    schema: &'s crate::Schema,
    def: &'s ast::InputValueDefinition,
    one_of: bool,
) -> Option<&'s Name> {
    let name = match &*def.ty {
        ast::Type::NonNullNamed(name) => name,
        ast::Type::Named(name) if one_of => name,
        _ => return None,
    };
    schema.get_input_object(name).map(|_| name)
}

enum Pending {
    /// An ordinary input object waits for this many required fields to become finite.
    AllOf(usize),
    /// A OneOf input object waits for any alternative to become finite.
    OneOf,
}

/// Implements InputObjectHasUnbreakableCycle from GraphQL September 2026 §3.10 for every input
/// object of a schema at once.
///
/// The input objects that accept a finite value form the least fixed point of: an ordinary input
/// object is finite when every input object its fields require is finite, and a OneOf input
/// object is finite when any alternative is finite or requires no input object. A worklist
/// computes it in time linear in the number of fields, so the result does not depend on the
/// path a type is reached through and shared references are not revisited per path.
pub(crate) struct InputObjectCycles {
    /// Finite input objects, with the number of input object names on the path to the deepest
    /// required field of their shallowest finite value, counting the input object itself.
    depth: HashMap<Name, usize>,
    /// For every input object without a finite value, the field whose type also lacks one and
    /// that the reported cycle trace follows, with the input object it references.
    blocked_by: HashMap<Name, (Node<ast::InputValueDefinition>, Name)>,
}

impl InputObjectCycles {
    pub(crate) fn new(schema: &crate::Schema) -> Self {
        let mut pending: HashMap<&Name, Pending> = HashMap::default();
        let mut referrers: HashMap<&Name, Vec<&Name>> = HashMap::default();
        let mut depth: HashMap<Name, usize> = HashMap::default();
        let mut queue = VecDeque::new();

        for (name, ty) in &schema.types {
            let ExtendedType::InputObject(input_object) = ty else {
                continue;
            };
            let one_of = input_object.directives.has("oneOf");
            let mut required = 0;
            let mut has_free_alternative = input_object.fields.is_empty();
            for field in input_object.fields.values() {
                match required_input_object(schema, field, one_of) {
                    Some(target) => {
                        required += 1;
                        referrers.entry(target).or_default().push(name);
                    }
                    None => has_free_alternative = true,
                }
            }
            let finite = if one_of {
                has_free_alternative
            } else {
                required == 0
            };
            if finite {
                depth.insert(name.clone(), 1);
                queue.push_back(name);
            } else if one_of {
                pending.insert(name, Pending::OneOf);
            } else {
                pending.insert(name, Pending::AllOf(required));
            }
        }

        // First-in, first-out processing finalizes input objects in nondecreasing depth order.
        // A OneOf input object therefore takes the depth of its shallowest finite alternative,
        // and an ordinary input object the depth of its deepest required field.
        while let Some(name) = queue.pop_front() {
            let next_depth = depth[name].saturating_add(1);
            for &referrer in referrers.get(name).into_iter().flatten() {
                if depth.contains_key(referrer) {
                    continue;
                }
                let now_finite = match pending.get_mut(referrer) {
                    Some(Pending::OneOf) => true,
                    Some(Pending::AllOf(remaining)) => {
                        *remaining -= 1;
                        *remaining == 0
                    }
                    None => false,
                };
                if now_finite {
                    depth.insert(referrer.clone(), next_depth);
                    queue.push_back(referrer);
                }
            }
        }

        // Every field of a OneOf input object without a finite value references another such
        // input object; follow the last one, as earlier alternatives were tried first. An ordinary
        // input object follows its first required field without a finite value.
        let mut blocked_by = HashMap::default();
        for (name, pending) in pending {
            if depth.contains_key(name) {
                continue;
            }
            let Some(input_object) = schema.get_input_object(name) else {
                continue;
            };
            let one_of = matches!(pending, Pending::OneOf);
            let mut blocking = input_object.fields.values().filter_map(|field| {
                required_input_object(schema, field, one_of)
                    .filter(|target| !depth.contains_key(*target))
                    .map(|target| (field.node.clone(), target.clone()))
            });
            let edge = if one_of {
                blocking.next_back()
            } else {
                blocking.next()
            };
            if let Some(edge) = edge {
                blocked_by.insert(name.clone(), edge);
            }
        }

        Self { depth, blocked_by }
    }

    fn check(
        &self,
        input_object: &InputObjectType,
    ) -> Result<(), CycleError<ast::InputValueDefinition>> {
        if let Some(&depth) = self.depth.get(&input_object.name) {
            return if depth > DEFAULT_RECURSION_LIMIT {
                Err(CycleError::Limit(RecursionLimitError {}))
            } else {
                Ok(())
            };
        }
        let mut recursion_stack = RecursionStack::with_root(input_object.name.clone());
        self.trace_cycle(recursion_stack.guard(), &input_object.name)
    }

    /// Follows the fields that lack a finite value until one returns to an input object on the
    /// current path. Each input object without a finite value has exactly one such field to
    /// follow, so this walks a single path bounded by the recursion limit.
    fn trace_cycle(
        &self,
        mut seen: RecursionGuard<'_>,
        name: &Name,
    ) -> Result<(), CycleError<ast::InputValueDefinition>> {
        let Some((field, target)) = self.blocked_by.get(name) else {
            return Ok(());
        };
        if seen.contains(target) {
            return Err(CycleError::Recursed(vec![field.clone()]));
        }
        self.trace_cycle(seen.push(target)?, target)
            .map_err(|err| err.trace(field))
    }
}

pub(crate) fn validate_input_object_definition(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    built_in_scalars: &mut BuiltInScalars,
    cycles: &InputObjectCycles,
    input_object: &Node<InputObjectType>,
) {
    super::directive::validate_directives(
        diagnostics,
        Some(schema),
        input_object.directives.iter_ast(),
        ast::DirectiveLocation::InputObject,
        // input objects don't use variables
        Default::default(),
    );

    // Spec: https://spec.graphql.org/September2026/#sec-Input-Object-Extensions.Type-Validation
    for one_of in input_object.directives.get_all("oneOf") {
        if one_of.origin.extension_id().is_some() {
            diagnostics.push(
                one_of.location(),
                DiagnosticData::OneOfInputObjectExtension {
                    name: input_object.name.clone(),
                },
            );
        }
    }

    if input_object.directives.has("oneOf") {
        for field in input_object.fields.values() {
            if field.ty.is_non_null() {
                diagnostics.push(
                    field.ty.location(),
                    DiagnosticData::NonNullableOneOfField {
                        name: input_object.name.clone(),
                        field: field.name.clone(),
                    },
                );
            }
            if let Some(default) = &field.default_value {
                diagnostics.push(
                    default.location(),
                    DiagnosticData::OneOfFieldDefault {
                        name: input_object.name.clone(),
                        field: field.name.clone(),
                    },
                );
            }
        }
    }

    for field in input_object.fields.values() {
        if let Some(default) = &field.default_value {
            super::value::value_of_correct_type(diagnostics, schema, &field.ty, default);
        }
        if field.is_required() {
            if let Some(deprecated) = field.directives.get("deprecated") {
                diagnostics.push(
                    deprecated.location(),
                    DiagnosticData::DeprecatedRequiredInputValue {
                        name: field.name.clone(),
                        describe: "input field",
                    },
                );
            }
        }
    }

    match cycles.check(input_object) {
        Ok(_) => {}
        Err(CycleError::Recursed(trace)) => diagnostics.push(
            input_object.location(),
            DiagnosticData::RecursiveInputObjectDefinition {
                name: input_object.name.clone(),
                trace,
            },
        ),
        Err(CycleError::Limit(_)) => {
            diagnostics.push(
                input_object.location(),
                DiagnosticData::DeeplyNestedType {
                    name: input_object.name.clone(),
                    describe_type: "input object",
                },
            );
        }
    }

    // Fields in an Input Object Definition must be unique
    //
    // Returns Unique Definition error.
    let fields: Vec<_> = input_object
        .fields
        .values()
        .map(|c| c.node.clone())
        .collect();
    validate_input_value_definitions(
        diagnostics,
        schema,
        built_in_scalars,
        &fields,
        ast::DirectiveLocation::InputFieldDefinition,
        "an input object field",
    );

    // validate there is at least one input value on the input object type
    // https://spec.graphql.org/draft/#sel-HAHhBXDBABAB5BvgD
    if input_object.fields.is_empty() {
        diagnostics.push(
            input_object.location(),
            DiagnosticData::EmptyInputValueSet {
                type_name: input_object.name.clone(),
                type_location: input_object.location(),
                extensions_locations: input_object
                    .extensions()
                    .iter()
                    .map(|ext| ext.location())
                    .collect(),
            },
        );
    }
}

pub(crate) fn validate_argument_definitions(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    built_in_scalars: &mut BuiltInScalars,
    input_values: &[Node<ast::InputValueDefinition>],
    directive_location: ast::DirectiveLocation,
) {
    validate_input_value_definitions(
        diagnostics,
        schema,
        built_in_scalars,
        input_values,
        directive_location,
        "an argument",
    );

    let mut seen: HashMap<Name, &Node<ast::InputValueDefinition>> = HashMap::default();
    for input_value in input_values {
        let name = &input_value.name;
        if let Some(prev_value) = seen.get(name) {
            let (original_definition, redefined_definition) =
                (prev_value.location(), input_value.location());

            diagnostics.push(
                original_definition,
                DiagnosticData::UniqueInputValue {
                    name: name.clone(),
                    original_definition,
                    redefined_definition,
                },
            );
        } else {
            seen.insert(name.clone(), input_value);
        }
    }
}

pub(crate) fn validate_input_value_definitions(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    built_in_scalars: &mut BuiltInScalars,
    input_values: &[Node<ast::InputValueDefinition>],
    directive_location: ast::DirectiveLocation,
    describe: &'static str,
) {
    for input_value in input_values {
        crate::schema::validation::validate_type_system_name(
            diagnostics,
            &input_value.name,
            describe,
        );
        super::directive::validate_directives(
            diagnostics,
            Some(schema),
            input_value.directives.iter(),
            directive_location,
            Default::default(), // No variables in an input value definition
        );
        // Input values must only contain input types.
        let loc = input_value.location();
        let named_type = input_value.ty.inner_named_type();
        let is_built_in = built_in_scalars.record_type_ref(schema, named_type);
        if let Some(field_ty) = schema.types.get(named_type) {
            if !field_ty.is_input_type() {
                diagnostics.push(
                    loc,
                    DiagnosticData::InputType {
                        name: input_value.name.clone(),
                        describe_type: field_ty.describe(),
                        type_location: input_value.ty.location(),
                    },
                );
            }
            // TODO: Validate default values in reed-compiler 2.0
            // https://github.com/apollographql/apollo-rs/issues/928
            //
            // if let Some(default) = &input_value.default_value {
            //     let var_defs = &[];
            //     value_of_correct_type(diagnostics, schema, &input_value.ty, default, var_defs);
            // }
        } else if is_built_in {
            // `validate_schema()` will insert the missing definition
        } else {
            let loc = named_type.location();
            diagnostics.push(
                loc,
                DiagnosticData::UndefinedDefinition {
                    name: named_type.clone(),
                },
            );
        }
    }
}
