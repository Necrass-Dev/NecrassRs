//! In-memory Rust generation from a validated Reed schema.
//!
//! Use [`crate::build`] for normal Cargo integration and editable resolver
//! synchronization. This module only generates disposable contract source.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use reed_compiler::{
    Schema,
    ast::{NamedType, Type},
    parser::SourceSpan,
    schema::{ComponentName, ExtendedType},
    validation::Valid,
};

/// Returns Rust source containing embedded SDL, argument types, resolver traits,
/// and a schema dispatcher. Does not write files or synchronize user source.
///
/// The output expects a compatible `necrassrs` dependency in the consumer.
/// Field and argument names preserve SDL case, with escaping for Rust identifiers.
/// Fields without arguments receive empty `Args` structs. Default resolver
/// methods panic when their returned futures are polled.
///
/// # Errors
///
/// Returns [`CodegenError`] for unsupported schema types.
/// Generated query and mutation contracts support built-in scalars, enums,
/// ordinary input objects, lists, nullable wrappers, and owned Object results
/// with nullable/list wrappers, leaf fields, recursive relationships, and
/// abstract results. Custom scalars and borrowed Objects are not yet supported.
///
/// ```
/// use reed_compiler::Schema;
/// let schema = Schema::parse_and_validate(
///     "type Query { hello: String! }", "schema.graphql",
/// ).unwrap();
/// let source = necrassrs_build::codegen::generate(&schema)?;
/// assert!(source.contains("QueryResolver"));
/// # Ok::<(), necrassrs_build::codegen::CodegenError>(())
/// ```
pub fn generate(schema: &Valid<Schema>) -> Result<String, CodegenError> {
    generate_with_config(schema, &crate::directives::DirectiveConfig::default())
}

/// Generates Rust contracts and dispatchers using the provided directive configuration.
pub fn generate_with_config(
    schema: &Valid<Schema>,
    config: &crate::directives::DirectiveConfig,
) -> Result<String, CodegenError> {
    generate_with_relay(schema, config, &crate::relay::RelayConfig::default())
}

/// Generates Rust contracts and dispatchers using directive and Relay configurations.
pub fn generate_with_relay(
    schema: &Valid<Schema>,
    config: &crate::directives::DirectiveConfig,
    relay: &crate::relay::RelayConfig,
) -> Result<String, CodegenError> {
    let root_types = root_type_names(schema);
    let relay_plan = crate::relay::RelayPlan::resolve(schema, relay, &root_types)?;
    let runtime_directives = crate::directives::collect_runtime_directives(schema, config)?;
    let types = generate_types(schema, &relay_plan)?;
    let fields = generate_fields(schema, &relay_plan);
    let directives = crate::directives::generate_directives_module(schema, &runtime_directives)?;
    let resolvers = generate_resolvers(schema)?;
    let dispatch = generate_dispatch(schema, config, &runtime_directives, &relay_plan)?;
    let sdl = if config.codegen_directives.is_empty() {
        schema.to_string()
    } else {
        let excluded: Vec<&str> = config
            .codegen_directives
            .iter()
            .map(String::as_str)
            .collect();
        schema.to_sdl_without_directives(&excluded)
    };

    Ok(quote! {
        pub const SDL: &str = #sdl;

        #types
        #fields
        #directives
        #resolvers
        #dispatch
    }
    .to_string())
}

fn kosaraju(graph: &[Vec<usize>]) -> Vec<usize> {
    struct Frame {
        node: usize,
        next_neighbor: usize,
    }

    let mut visited = vec![false; graph.len()];
    let mut order = Vec::with_capacity(graph.len());
    let mut stack = Vec::<Frame>::new();

    for start in 0..graph.len() {
        if visited[start] {
            continue;
        }

        visited[start] = true;
        stack.push(Frame {
            node: start,
            next_neighbor: 0,
        });

        while let Some(frame) = stack.last_mut() {
            if frame.next_neighbor < graph[frame.node].len() {
                let neighbor = graph[frame.node][frame.next_neighbor];
                frame.next_neighbor += 1;

                if !visited[neighbor] {
                    visited[neighbor] = true;
                    stack.push(Frame {
                        node: neighbor,
                        next_neighbor: 0,
                    });
                }
            } else {
                let finished = frame.node;
                stack.pop();
                order.push(finished);
            }
        }
    }

    let mut reversed = vec![Vec::new(); graph.len()];

    for (node, neighbors) in graph.iter().enumerate() {
        for &neighbor in neighbors {
            reversed[neighbor].push(node);
        }
    }

    let mut components = vec![usize::MAX; graph.len()];
    let mut component_id = 0;
    let mut pending = Vec::new();

    for &start in order.iter().rev() {
        if components[start] != usize::MAX {
            continue;
        }

        components[start] = component_id;
        pending.push(start);

        while let Some(node) = pending.pop() {
            for &neighbor in &reversed[node] {
                if components[neighbor] == usize::MAX {
                    components[neighbor] = component_id;
                    pending.push(neighbor);
                }
            }
        }

        component_id += 1;
    }

    components
}

pub(crate) fn boxed_input_fields(
    schema: &Valid<Schema>,
) -> std::collections::HashSet<(reed_compiler::Name, reed_compiler::Name)> {
    use std::collections::{HashMap, HashSet};

    let inputs: Vec<_> = schema
        .types
        .values()
        .filter_map(|definition| match definition {
            ExtendedType::InputObject(input) => Some(input.as_ref()),
            _ => None,
        })
        .collect();
    let indices: HashMap<_, _> = inputs
        .iter()
        .enumerate()
        .map(|(index, input)| (input.name.clone(), index))
        .collect();
    let mut graph = vec![Vec::new(); inputs.len()];
    for (source, input) in inputs.iter().enumerate() {
        for field in input.fields.values() {
            match field.ty.as_ref() {
                Type::Named(target) | Type::NonNullNamed(target) => {
                    if let Some(&target) = indices.get(target) {
                        graph[source].push(target);
                    }
                }
                Type::List(_) | Type::NonNullList(_) => {}
            }
        }
    }

    let components = kosaraju(&graph);
    let mut boxed = HashSet::new();
    for (source, input) in inputs.iter().enumerate() {
        for field in input.fields.values() {
            if let Type::Named(target) = field.ty.as_ref()
                && let Some(&target) = indices.get(target)
                && components[source] == components[target]
            {
                boxed.insert((input.name.clone(), field.name.clone()));
            }
        }
    }
    boxed
}

fn generate_types(
    schema: &Valid<Schema>,
    relay_plan: &crate::relay::RelayPlan,
) -> Result<impl quote::ToTokens, CodegenError> {
    let boxed_fields = boxed_input_fields(schema);
    let root_types = root_type_names(schema);
    let mut named_types = Vec::new();
    let mut object_modules = Vec::new();

    for (type_name, definition) in &schema.types {
        if type_name.as_str().starts_with("__") {
            continue;
        }

        if let ExtendedType::Enum(enum_type) = definition {
            let name = format_ident!("r#{}", rust_name(type_name.as_str()));
            let variants = enum_type
                .values
                .keys()
                .map(|value| format_ident!("r#{}", rust_name(value.as_str())));

            named_types.push(quote! {
                #[derive(Clone)]
                pub enum #name {
                    #(#variants,)*
                }
            });
            continue;
        }

        if matches!(
            definition,
            ExtendedType::Union(_) | ExtendedType::Interface(_)
        ) {
            let members = abstract_member_names(schema, type_name)
                .expect("abstract output type must have concrete members");
            if let Some(root_member) = members.iter().find(|member| root_types.contains(member)) {
                return Err(CodegenError::new(
                    format!(
                        "Root object type '{root_member}' cannot be a member of abstract type '{type_name}'",
                    ),
                    schema,
                    type_name.location(),
                ));
            }
            named_types.push(generate_abstract_output_enum(
                schema,
                type_name.as_str(),
                &members,
                &root_types,
                relay_plan,
            )?);
            continue;
        }

        if let ExtendedType::InputObject(input_object) = definition {
            let name = format_ident!("r#{}", rust_name(type_name.as_str()));
            let message = format!("Expected a {type_name} input object");

            if input_object.directives.has("oneOf") {
                let (variants, conversions) = input_object
                    .fields
                    .iter()
                    .map(|(field_name, field)| {
                        let variant = format_ident!("r#{}", rust_name(field_name.as_str()));

                        // Only the selected payload's outermost type becomes non-null.
                        let payload_type = field.ty.as_ref().clone().non_null();
                        let mut payload = input_type(schema, &payload_type, &quote! { self })
                            .ok_or_else(|| {
                                CodegenError::new(
                                    format!(
                                        "Unsupported OneOf input type at {type_name}.{field_name}: {}",
                                        field.ty,
                                    ),
                                    schema,
                                    field.ty.location(),
                                )
                            })?;

                        let graphql_name = field_name.as_str();
                        let coordinate = format!("{type_name}.{field_name}");
                        let mut converted = list_item_value(
                            schema,
                            &payload_type,
                            &quote! { value },
                            &quote! { literal },
                            &coordinate,
                            &quote! { self },
                        )
                        .ok_or_else(|| {
                            CodegenError::new(
                                format!(
                                    "Unsupported OneOf input type at {type_name}.{field_name}: {}",
                                    field.ty,
                                ),
                                schema,
                                field.ty.location(),
                            )
                        })?;

                        if boxed_fields.contains(&(type_name.clone(), field_name.clone())) {
                            payload = quote! { ::std::boxed::Box<#payload> };
                            converted = quote! { ::std::boxed::Box::new(#converted) };
                        }

                        Ok((
                            quote! { #variant(#payload), },
                            quote! { #graphql_name => Ok(Self::#variant(#converted)), },
                        ))
                    })
                    .collect::<Result<(Vec<_>, Vec<_>), CodegenError>>()?;

                let selection_message =
                    format!("Expected exactly one non-null field in {type_name}");
                let unknown_message = format!("Unknown field in {type_name} input object");

                named_types.push(quote! {
                    #[allow(non_camel_case_types)]
                    pub enum #name {
                        #(#variants)*
                    }

                    impl #name {
                        pub(super) fn _from_graphql_value(
                            value: &::necrassrs::JsonValue,
                        ) -> ::core::result::Result<Self, ::necrassrs::ResolverError> {
                            Self::_from_graphql_value_with_literal(value, None)
                        }

                        pub(super) fn _from_graphql_value_with_literal(
                            value: &::necrassrs::JsonValue,
                            literal: ::core::option::Option<&::necrassrs::ScalarLiteral>,
                        ) -> ::core::result::Result<Self, ::necrassrs::ResolverError> {
                            let object = value
                                .as_object()
                                .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?;
                            if object.len() != 1 {
                                return Err(::necrassrs::ResolverError::new(#selection_message));
                            }
                            let (field, value) = object.iter().next().ok_or_else(|| {
                                ::necrassrs::ResolverError::new(#selection_message)
                            })?;
                            if value.is_null() {
                                return Err(::necrassrs::ResolverError::new(#selection_message));
                            }
                            let literal = match literal {
                                Some(::necrassrs::ScalarLiteral::Variable(_)) => literal,
                                Some(::necrassrs::ScalarLiteral::Object(fields)) => fields
                                    .iter()
                                    .find(|(name, _)| name.as_str() == field.as_str())
                                    .map(|(_, value)| value.as_ref()),
                                _ => None,
                            };
                            let _ = literal;
                            match field.as_str() {
                                #(#conversions)*
                                _ => Err(::necrassrs::ResolverError::new(#unknown_message)),
                            }
                        }
                    }
                });
                continue;
            }

            let (fields, field_values) = input_object
                .fields
                .iter()
                .map(|(field_name, field)| {
                    let graphql_name = field_name.as_str();
                    let member = format_ident!("r#{}", rust_name(graphql_name));
                    let boxed = boxed_fields.contains(&(type_name.clone(), field_name.clone()));
                    let ty = if boxed {
                        field.ty.as_ref().clone().non_null()
                    } else {
                        field.ty.as_ref().clone()
                    };
                    let mut field_type =
                        input_type(schema, &ty, &quote! { self }).ok_or_else(|| {
                            CodegenError::new(
                                format!(
                                    "Unsupported input type at {type_name}.{field_name}: {}",
                                    field.ty,
                                ),
                                schema,
                                field.ty.location(),
                            )
                        })?;
                    let coordinate = format!("{type_name}.{field_name}");
                    let lookup = quote! { object.get(#graphql_name) };
                    let literal = quote! {
                        match literal {
                            Some(::necrassrs::ScalarLiteral::Variable(_)) => literal,
                            Some(::necrassrs::ScalarLiteral::Object(fields)) => fields
                                .iter()
                                .find(|(name, _)| name.as_str() == #graphql_name)
                                .map(|(_, value)| value.as_ref()),
                            _ => None,
                        }
                    };
                    let field_value = if boxed {
                        field_type = quote! {
                            ::necrassrs::GraphQLInput<::std::boxed::Box<#field_type>>
                        };
                        list_item_value(
                            schema,
                            &ty,
                            &quote! { value },
                            &literal,
                            &coordinate,
                            &quote! { self },
                        )
                        .map(|value| {
                            nullable_input(&lookup, &quote! { ::std::boxed::Box::new(#value) })
                        })
                    } else {
                        input_position_value(
                            schema,
                            &ty,
                            &lookup,
                            &literal,
                            &coordinate,
                            &quote! { self },
                        )
                    }
                    .ok_or_else(|| {
                        CodegenError::new(
                            format!(
                                "Unsupported input type at {type_name}.{field_name}: {}",
                                field.ty,
                            ),
                            schema,
                            field.ty.location(),
                        )
                    })?;

                    Ok((
                        quote! { pub #member: #field_type, },
                        quote! { #member: #field_value, },
                    ))
                })
                .collect::<Result<(Vec<_>, Vec<_>), CodegenError>>()?;

            named_types.push(quote! {
                pub struct #name {
                    #(#fields)*
                }

                impl #name {
                    pub(super) fn _from_graphql_value(
                        value: &::necrassrs::JsonValue,
                    ) -> ::core::result::Result<Self, ::necrassrs::ResolverError> {
                        Self::_from_graphql_value_with_literal(value, None)
                    }

                    pub(super) fn _from_graphql_value_with_literal(
                        value: &::necrassrs::JsonValue,
                        literal: ::core::option::Option<&::necrassrs::ScalarLiteral>,
                    ) -> ::core::result::Result<Self, ::necrassrs::ResolverError> {
                        let _ = literal;
                        let object = value
                            .as_object()
                            .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?;

                        Ok(Self {
                            #(#field_values)*
                        })
                    }
                }
            });
            continue;
        }

        let ExtendedType::Object(object) = definition else {
            continue;
        };
        let object_name = format_ident!("r#{}", rust_name(type_name.as_str()));
        let mut field_modules = Vec::new();

        for (field_name, field) in &object.fields {
            if is_stored_field(schema, type_name.as_str(), field, &root_types) {
                continue;
            }
            let field_name = field_name.as_str();
            let field_ident = format_ident!("r#{}", rust_name(field_name));
            let mapped_argument_names = field
                .arguments
                .iter()
                .map(|argument| rust_name(argument.name.as_str()))
                .collect::<Vec<_>>();
            let (argument_names, argument_types) = field
                .arguments
                .iter()
                .map(|argument| {
                    let argument_type = input_type(
                        schema,
                        argument.ty.as_ref(),
                        &quote! { super::super },
                    )
                    .ok_or_else(|| {
                        CodegenError::new(
                            format!(
                                "Unsupported argument type at {type_name}.{field_name}({}): {}",
                                argument.name, argument.ty,
                            ),
                            schema,
                            argument.ty.location(),
                        )
                    })?;

                    Ok((
                        format_ident!("r#{}", rust_name(argument.name.as_str())),
                        argument_type,
                    ))
                })
                .collect::<Result<(Vec<_>, Vec<_>), CodegenError>>()?;

            if composite_output_name(schema, &field.ty).is_some() {
                let selection_field = selection_field_ident(&mapped_argument_names);
                field_modules.push(quote! {
                    pub mod #field_ident {
                        pub struct Args {
                            #(pub #argument_names: #argument_types,)*
                            pub(in super::super::super) #selection_field: ::necrassrs::Selection,
                        }

                        impl Args {
                            pub fn selection(&self) -> &::necrassrs::Selection {
                                &self.#selection_field
                            }
                        }
                    }
                });
            } else {
                field_modules.push(quote! {
                    pub mod #field_ident {
                        pub struct Args {
                            #(pub #argument_names: #argument_types,)*
                        }
                    }
                });
            }
        }

        object_modules.push(quote! {
            pub mod #object_name {
                #(#field_modules)*
            }
        });
    }

    Ok(quote! {
        #[allow(dead_code, non_snake_case, non_camel_case_types)]
        pub mod types {
            #(#named_types)*
            #(#object_modules)*
        }
    })
}

fn generate_fields(
    schema: &Valid<Schema>,
    relay_plan: &crate::relay::RelayPlan,
) -> impl quote::ToTokens {
    let root_types = root_type_names(schema);
    let object_modules = schema
        .types
        .iter()
        .filter_map(|(type_name, definition)| {
            if type_name.as_str().starts_with("__") {
                return None;
            }

            let ExtendedType::Object(object) = definition else {
                return None;
            };

            let graphql_type_name = type_name.as_str();
            let object_name = format_ident!("r#{}", rust_name(type_name.as_str()));
            let fields = object
                .fields
                .iter()
                .map(|(field_name, field)| {
                    let graphql_field_name = field_name.as_str();
                    let field_ident = format_ident!("r#{}", rust_name(graphql_field_name));
                    let field_impl =
                        if is_stored_field(schema, graphql_type_name, field, &root_types)
                            || relay_plan.is_builtin_object(graphql_type_name)
                        {
                            quote! {}
                        } else {
                            quote! {
                                impl ::necrassrs::Field for #field_ident {
                                    type Args =
                                        super::super::types::#object_name::#field_ident::Args;
                                }
                            }
                        };

                    quote! {
                        pub struct #field_ident;

                        impl ::necrassrs::FieldMarker for #field_ident {
                            const PARENT_TYPE: &'static str = #graphql_type_name;
                            const NAME: &'static str = #graphql_field_name;
                        }

                        #field_impl
                    }
                })
                .collect::<Vec<_>>();

            Some(quote! {
                pub mod #object_name {
                    #(#fields)*
                }
            })
        })
        .collect::<Vec<_>>();

    quote! {
        #[allow(dead_code, non_snake_case, non_camel_case_types)]
        pub mod fields {
            #(#object_modules)*
        }
    }
}

fn generate_resolvers(schema: &Valid<Schema>) -> Result<impl quote::ToTokens, CodegenError> {
    let query = schema
        .schema_definition
        .query
        .as_ref()
        .and_then(|name| schema.get_object(name.as_str()))
        .ok_or_else(|| {
            CodegenError::new(
                "A query root object is required",
                schema,
                schema.schema_definition.location(),
            )
        })?;
    let roots = std::iter::once(query)
        .chain(
            schema
                .schema_definition
                .mutation
                .as_ref()
                .and_then(|name| schema.get_object(name.as_str())),
        )
        .chain(
            schema
                .schema_definition
                .subscription
                .as_ref()
                .and_then(|name| schema.get_object(name.as_str())),
        );
    let resolvers = roots.map(|root| {
        let resolver_name = format_ident!("{}Resolver", rust_name(root.name.as_str()));
        quote! {
            #[allow(dead_code, non_camel_case_types, non_snake_case)]
            pub trait #resolver_name<C> {}
        }
    });

    Ok(quote! {
        pub mod resolvers {
            #(#resolvers)*
        }
    })
}

pub(crate) fn composite_output_name<'a>(schema: &Schema, ty: &'a Type) -> Option<&'a NamedType> {
    let name = ty.inner_named_type();
    matches!(
        schema.types.get(name),
        Some(ExtendedType::Object(_) | ExtendedType::Interface(_) | ExtendedType::Union(_))
    )
    .then_some(name)
}

pub(crate) fn root_type_names(schema: &Schema) -> Vec<&str> {
    schema
        .schema_definition
        .query
        .as_ref()
        .into_iter()
        .chain(schema.schema_definition.mutation.as_ref())
        .chain(schema.schema_definition.subscription.as_ref())
        .map(|name| name.as_str())
        .collect()
}

pub(crate) fn is_stored_field(
    schema: &Schema,
    parent_type: &str,
    field: &reed_compiler::ast::FieldDefinition,
    root_types: &[&str],
) -> bool {
    !root_types.contains(&parent_type)
        && field.arguments.is_empty()
        && matches!(
            schema.types.get(field.ty.inner_named_type()),
            Some(ExtendedType::Scalar(_) | ExtendedType::Enum(_))
        )
}

pub(crate) fn non_root_object_names(schema: &Schema, root_types: &[&str]) -> Vec<String> {
    schema
        .types
        .iter()
        .filter_map(|(name, definition)| {
            let ExtendedType::Object(_) = definition else {
                return None;
            };
            if name.as_str().starts_with("__") || root_types.contains(&name.as_str()) {
                return None;
            }
            Some(name.as_str().to_owned())
        })
        .collect()
}

fn selection_field_ident(mapped_argument_names: &[String]) -> proc_macro2::Ident {
    let mut candidate = String::from("_selection");
    while mapped_argument_names.iter().any(|name| name == &candidate) {
        candidate.push('_');
    }
    format_ident!("{candidate}")
}

fn object_struct_type(type_name: &str) -> TokenStream {
    let name = format_ident!("r#{}", rust_name(type_name));
    quote! { crate::resolvers::#name }
}

fn object_variant_ident(type_name: &str) -> proc_macro2::Ident {
    format_ident!("r#{}", rust_name(type_name))
}

pub(crate) fn abstract_member_names<'a>(
    schema: &'a Schema,
    name: &NamedType,
) -> Option<Vec<&'a str>> {
    match schema.types.get(name)? {
        ExtendedType::Union(union_type) => Some(
            union_type
                .members
                .iter()
                .map(<ComponentName as AsRef<str>>::as_ref)
                .collect(),
        ),
        ExtendedType::Interface(_) => Some(
            schema
                .types
                .iter()
                .filter_map(|(type_name, definition)| {
                    let ExtendedType::Object(object) = definition else {
                        return None;
                    };
                    object
                        .implements_interfaces
                        .iter()
                        .any(|interface| interface == name)
                        .then(|| type_name.as_str())
                })
                .collect(),
        ),
        _ => None,
    }
}

fn relay_node_output_type(
    schema: &Schema,
    ty: &Type,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    types_path: &TokenStream,
) -> Result<TokenStream, CodegenError> {
    if let Some(composite) = composite_output_type(schema, ty, root_types, relay_plan, types_path) {
        return Ok(composite);
    }
    output_type(schema, ty, types_path).ok_or_else(|| {
        CodegenError::new(
            format!("Unsupported Relay node type: {ty}"),
            schema,
            ty.inner_named_type().location(),
        )
    })
}

fn object_rust_type(
    schema: &Schema,
    name: &str,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    types_path: &TokenStream,
) -> Result<TokenStream, CodegenError> {
    if relay_plan.is_page_info(name) {
        return Ok(quote! { ::necrassrs::relay::PageInfo });
    }
    if let Some(edge) = relay_plan.edge(name) {
        let node_ty =
            relay_node_output_type(schema, &edge.node_ty, root_types, relay_plan, types_path)?;
        return Ok(quote! { ::necrassrs::relay::Edge<#node_ty> });
    }
    if let Some(conn) = relay_plan.connection(name) {
        let node_ty =
            relay_node_output_type(schema, &conn.node_ty, root_types, relay_plan, types_path)?;
        return Ok(quote! { ::necrassrs::relay::Connection<#node_ty> });
    }
    Ok(object_struct_type(name))
}

fn relay_edge_struct_ident(edge_name: &str) -> proc_macro2::Ident {
    format_ident!("RelayEdgeValue_{}", rust_name(edge_name))
}

fn relay_connection_struct_ident(conn_name: &str) -> proc_macro2::Ident {
    format_ident!("RelayConnectionValue_{}", rust_name(conn_name))
}

fn generate_abstract_output_enum(
    schema: &Schema,
    type_name: &str,
    members: &[&str],
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
) -> Result<TokenStream, CodegenError> {
    let name = format_ident!("r#{}", rust_name(type_name));
    let variants: Vec<_> = members
        .iter()
        .map(|member| {
            let member_type =
                object_rust_type(schema, member, root_types, relay_plan, &quote! { self })?;
            let variant = object_variant_ident(member);
            Ok(quote! { #variant(#member_type) })
        })
        .collect::<Result<Vec<_>, CodegenError>>()?;

    if variants.is_empty() {
        Ok(quote! { pub enum #name {} })
    } else {
        Ok(quote! {
            pub enum #name {
                #(#variants,)*
            }
        })
    }
}

fn named_composite_output_type(
    schema: &Schema,
    name: &NamedType,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match schema.types.get(name)? {
        ExtendedType::Object(_) if !root_types.contains(&name.as_str()) => {
            object_rust_type(schema, name.as_str(), root_types, relay_plan, types_path).ok()
        }
        ExtendedType::Interface(_) | ExtendedType::Union(_) => {
            let output_name = format_ident!("r#{}", rust_name(name.as_str()));
            let valid = abstract_member_names(schema, name)?
                .into_iter()
                .all(|member| !root_types.contains(&member));
            valid.then(|| quote! { #types_path::#output_name })
        }
        _ => None,
    }
}

fn composite_output_type(
    schema: &Schema,
    ty: &Type,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => {
            named_composite_output_type(schema, name, root_types, relay_plan, types_path)
        }
        Type::Named(name) => {
            let output =
                named_composite_output_type(schema, name, root_types, relay_plan, types_path)?;
            Some(quote! { ::core::option::Option<#output> })
        }
        Type::NonNullList(item) => {
            let item = composite_output_type(schema, item, root_types, relay_plan, types_path)?;
            Some(quote! { ::std::vec::Vec<#item> })
        }
        Type::List(item) => {
            let item = composite_output_type(schema, item, root_types, relay_plan, types_path)?;
            Some(quote! { ::core::option::Option<::std::vec::Vec<#item>> })
        }
    }
}

fn wrap_object_variant_value(
    schema: &Schema,
    name: &str,
    value: &TokenStream,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    variant_enum: &TokenStream,
) -> TokenStream {
    let use_arc = !relay_plan.is_empty();
    if relay_plan.is_page_info(name) {
        return value.clone();
    }
    if let Some(edge) = relay_plan.edge(name) {
        let edge_struct = relay_edge_struct_ident(name);
        let wrapped_node = wrap_relay_node_value(
            schema,
            &edge.node_ty,
            &quote! { __edge.node },
            root_types,
            relay_plan,
            variant_enum,
        );
        return quote! {
            {
                let __edge = #value;
                ::std::sync::Arc::new(#edge_struct {
                    cursor: __edge.cursor,
                    node: #wrapped_node,
                })
            }
        };
    }
    if let Some(conn) = relay_plan.connection(name) {
        let conn_struct = relay_connection_struct_ident(name);
        let edge_struct = relay_edge_struct_ident(&conn.edge_type);
        let wrapped_node = wrap_relay_node_value(
            schema,
            &conn.node_ty,
            &quote! { __edge.node },
            root_types,
            relay_plan,
            variant_enum,
        );
        return quote! {
            {
                let __conn = #value;
                #conn_struct {
                    edges: __conn
                        .edges
                        .into_iter()
                        .map(|__edge| {
                            ::std::sync::Arc::new(#edge_struct {
                                cursor: __edge.cursor,
                                node: #wrapped_node,
                            })
                        })
                        .collect(),
                    page_info: __conn.page_info,
                }
            }
        };
    }
    if use_arc {
        quote! { ::std::sync::Arc::new(#value) }
    } else {
        value.clone()
    }
}

fn wrap_relay_node_named_composite(
    schema: &Schema,
    name: &NamedType,
    value: &TokenStream,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    variant_enum: &TokenStream,
) -> TokenStream {
    match schema.types.get(name) {
        Some(ExtendedType::Object(_)) => {
            let variant = object_variant_ident(name.as_str());
            let payload = wrap_object_variant_value(
                schema,
                name.as_str(),
                value,
                root_types,
                relay_plan,
                variant_enum,
            );
            quote! { #variant_enum::#variant(#payload) }
        }
        Some(ExtendedType::Interface(_) | ExtendedType::Union(_)) => {
            let abstract_name = format_ident!("r#{}", rust_name(name.as_str()));
            let arms = abstract_member_names(schema, name)
                .expect("validated abstract node type must have members")
                .into_iter()
                .map(|member| {
                    let variant = object_variant_ident(member);
                    let payload = wrap_object_variant_value(
                        schema,
                        member,
                        &quote! { __member },
                        root_types,
                        relay_plan,
                        variant_enum,
                    );
                    quote! {
                        super::types::#abstract_name::#variant(__member) =>
                            #variant_enum::#variant(#payload)
                    }
                });
            quote! {
                match #value {
                    #(#arms,)*
                }
            }
        }
        _ => unreachable!("only composite node types use composite wrapper"),
    }
}

fn wrap_relay_node_value(
    schema: &Schema,
    node_ty: &Type,
    value: &TokenStream,
    root_types: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    variant_enum: &TokenStream,
) -> TokenStream {
    if composite_output_name(schema, node_ty).is_some() {
        match node_ty {
            Type::NonNullNamed(name) => wrap_relay_node_named_composite(
                schema,
                name,
                value,
                root_types,
                relay_plan,
                variant_enum,
            ),
            Type::Named(name) => {
                let wrapped = wrap_relay_node_named_composite(
                    schema,
                    name,
                    &quote! { __node },
                    root_types,
                    relay_plan,
                    variant_enum,
                );
                quote! { (#value).map(|__node| #wrapped) }
            }
            _ => unreachable!("Relay node cannot be a list"),
        }
    } else {
        quote! { ::std::sync::Arc::new(#value) }
    }
}

fn named_composite_output_value(
    schema: &Schema,
    name: &NamedType,
    value: &TokenStream,
    root_types: &[&str],
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
) -> Option<TokenStream> {
    let variant_enum = if has_directives {
        quote! { ObjectValueInner }
    } else {
        quote! { ObjectValue }
    };
    match schema.types.get(name)? {
        ExtendedType::Object(_) if !root_types.contains(&name.as_str()) => {
            let variant = object_variant_ident(name.as_str());
            let payload = wrap_object_variant_value(
                schema,
                name.as_str(),
                value,
                root_types,
                relay_plan,
                &variant_enum,
            );
            if has_directives {
                Some(quote! {
                    ::necrassrs::ResolvedValue::Object(Box::new(ObjectValue {
                        inner: ObjectValueInner::#variant(#payload),
                        directives: ::std::sync::Arc::clone(&__object_directives),
                    }))
                })
            } else {
                Some(quote! {
                    ::necrassrs::ResolvedValue::Object(Box::new(
                        ObjectValue::#variant(#payload)
                    ))
                })
            }
        }
        ExtendedType::Interface(_) | ExtendedType::Union(_) => {
            let abstract_name = format_ident!("r#{}", rust_name(name.as_str()));
            let arms = abstract_member_names(schema, name)?
                .into_iter()
                .map(|member| {
                    if root_types.contains(&member) {
                        return None;
                    }
                    let variant = object_variant_ident(member);
                    let payload = wrap_object_variant_value(
                        schema,
                        member,
                        &quote! { value },
                        root_types,
                        relay_plan,
                        &variant_enum,
                    );
                    if has_directives {
                        Some(quote! {
                            super::types::#abstract_name::#variant(value) =>
                                ::necrassrs::ResolvedValue::Object(Box::new(ObjectValue {
                                    inner: ObjectValueInner::#variant(#payload),
                                    directives: ::std::sync::Arc::clone(&__object_directives),
                                }))
                        })
                    } else {
                        Some(quote! {
                            super::types::#abstract_name::#variant(value) =>
                                ::necrassrs::ResolvedValue::Object(Box::new(
                                    ObjectValue::#variant(#payload)
                                ))
                        })
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            Some(quote! {
                match #value {
                    #(#arms,)*
                }
            })
        }
        _ => None,
    }
}

fn composite_output_value(
    schema: &Schema,
    ty: &Type,
    value: &TokenStream,
    root_types: &[&str],
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => named_composite_output_value(
            schema,
            name,
            value,
            root_types,
            has_directives,
            relay_plan,
        ),
        Type::Named(name) => {
            let output = named_composite_output_value(
                schema,
                name,
                &quote! { value },
                root_types,
                has_directives,
                relay_plan,
            )?;
            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => #output,
                }
            })
        }
        Type::NonNullList(item) => {
            let item = composite_output_value(
                schema,
                item,
                &quote! { item },
                root_types,
                has_directives,
                relay_plan,
            )?;
            Some(quote! {
                {
                    let mut items = ::std::vec::Vec::new();
                    for item in #value {
                        items.push(#item);
                    }
                    ::necrassrs::ResolvedValue::List(items)
                }
            })
        }
        Type::List(item) => {
            let item = composite_output_value(
                schema,
                item,
                &quote! { item },
                root_types,
                has_directives,
                relay_plan,
            )?;
            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => {
                        let mut items = ::std::vec::Vec::new();
                        for item in value {
                            items.push(#item);
                        }
                        ::necrassrs::ResolvedValue::List(items)
                    }
                }
            })
        }
    }
}

fn build_field_arguments(
    schema: &Valid<Schema>,
    parent_type: &str,
    field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
) -> Result<Vec<TokenStream>, CodegenError> {
    let mapped_argument_names = field
        .arguments
        .iter()
        .map(|argument| rust_name(argument.name.as_str()))
        .collect::<Vec<_>>();
    let mut arguments = field
        .arguments
        .iter()
        .map(|argument| {
            let name = argument.name.as_str();
            let member = format_ident!("r#{}", rust_name(name));
            let coordinate = format!("{parent_type}.{field_name}({name})");
            let value = argument_value(
                schema,
                argument.ty.as_ref(),
                name,
                &coordinate,
                &quote! { super::types },
            )
            .ok_or_else(|| {
                CodegenError::new(
                    format!("Unsupported argument type at {coordinate}: {}", argument.ty),
                    schema,
                    argument.ty.location(),
                )
            })?;
            Ok(quote! { #member: #value, })
        })
        .collect::<Result<Vec<_>, CodegenError>>()?;
    if composite_output_name(schema, &field.ty).is_some() {
        let selection_field = selection_field_ident(&mapped_argument_names);
        arguments.push(quote! { #selection_field: _selection.clone(), });
    }
    Ok(arguments)
}

fn build_field_return_type_and_conversion(
    schema: &Valid<Schema>,
    parent_type: &str,
    field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
    root_types: &[&str],
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
) -> Result<(TokenStream, TokenStream), CodegenError> {
    if let Some(return_type) = composite_output_type(
        schema,
        &field.ty,
        root_types,
        relay_plan,
        &quote! { super::types },
    ) {
        let conversion = composite_output_value(
            schema,
            &field.ty,
            &quote! { value },
            root_types,
            has_directives,
            relay_plan,
        )
        .expect("Object output type and conversion must agree");
        return Ok((return_type, conversion));
    }
    let coordinate = format!("{parent_type}.{field_name}");
    let return_type = resolver_return_type(
        schema,
        parent_type,
        field_name,
        &field.ty,
        &quote! { super::types },
    )?;
    let conversion = output_value(
        schema,
        &field.ty,
        &quote! { value },
        &coordinate,
        &quote! { super::types },
    )
    .ok_or_else(|| {
        CodegenError::new(
            format!("Unsupported result type at {coordinate}: {}", field.ty),
            schema,
            field.ty.inner_named_type().location(),
        )
    })?;
    Ok((return_type, conversion))
}

#[allow(clippy::too_many_arguments)]
fn generate_stored_field_branch(
    schema: &Valid<Schema>,
    graphql_type_name: &str,
    graphql_field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
    field_name: &proc_macro2::Ident,
    field_type: &TokenStream,
    variant_enum: &TokenStream,
    variant: &proc_macro2::Ident,
    applied_directives: &[&reed_compiler::ast::Directive],
    bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    let coordinate = format!("{graphql_type_name}.{graphql_field_name}");
    let stored_type = resolver_return_type(
        schema,
        graphql_type_name,
        graphql_field_name,
        &field.ty,
        &quote! { super::types },
    )?;
    if applied_directives.is_empty() {
        let conversion = output_value_ref(
            schema,
            &field.ty,
            &quote! { value },
            &coordinate,
            &quote! { super::types },
        )
        .ok_or_else(|| {
            CodegenError::new(
                format!("Unsupported result type at {coordinate}: {}", field.ty),
                schema,
                field.ty.inner_named_type().location(),
            )
        })?;
        return Ok(quote! {
            (#variant_enum::#variant(object), #graphql_field_name) => {
                match ::necrassrs::read_stored_field::<#stored_type, _>(&object.#field_name) {
                    ::necrassrs::StoredValueRef::Value(value) => Ok(#conversion),
                    ::necrassrs::StoredValueRef::Error(error) => Err(error.clone()),
                    ::necrassrs::StoredValueRef::Unselected => Ok(
                        ::necrassrs::unselected_stored_field_error(
                            #graphql_type_name,
                            #graphql_field_name,
                        ),
                    ),
                }
            }
        });
    }
    let conversion = output_value(
        schema,
        &field.ty,
        &quote! { value },
        &coordinate,
        &quote! { super::types },
    )
    .ok_or_else(|| {
        CodegenError::new(
            format!("Unsupported result type at {coordinate}: {}", field.ty),
            schema,
            field.ty.inner_named_type().location(),
        )
    })?;
    let unselected_msg = format!(
        "Parent resolver did not provide a value for field '{graphql_type_name}.{graphql_field_name}'."
    );
    let inner_body = quote! {
        match ::necrassrs::read_stored_field::<#stored_type, _>(&object.#field_name) {
            ::necrassrs::StoredValueRef::Value(value) => Ok(value.clone()),
            ::necrassrs::StoredValueRef::Error(error) => Err(error.clone()),
            ::necrassrs::StoredValueRef::Unselected => Err(::necrassrs::ResolverError::new(#unselected_msg)),
        }
    };
    let (wrapped, dir_bounds) = crate::directives::wrap_field_with_directives(
        schema,
        applied_directives,
        field_type,
        &stored_type,
        false,
        inner_body,
        quote! { &self.directives },
        &quote! { _context },
        &quote! { super::types },
    )?;
    bounds.extend(dir_bounds);
    Ok(quote! {
        (#variant_enum::#variant(object), #graphql_field_name) => {
            let value = #wrapped;
            Ok(#conversion)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn generate_object_resolver_field_branch(
    schema: &Valid<Schema>,
    root_types: &[&str],
    config: &crate::directives::DirectiveConfig,
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
    input_objs_with_dirs: &std::collections::BTreeSet<String>,
    graphql_type_name: &str,
    rust_type: &TokenStream,
    object_name: &proc_macro2::Ident,
    variant_enum: &TokenStream,
    variant: &proc_macro2::Ident,
    graphql_field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
    field_name: &proc_macro2::Ident,
    field_type: &TokenStream,
    applied_directives: &[&reed_compiler::ast::Directive],
    bounds: &mut Vec<TokenStream>,
    object_uses_input_helpers: &mut bool,
) -> Result<TokenStream, CodegenError> {
    let arguments = build_field_arguments(schema, graphql_type_name, graphql_field_name, field)?;
    let (return_type, conversion) = build_field_return_type_and_conversion(
        schema,
        graphql_type_name,
        graphql_field_name,
        field,
        root_types,
        has_directives,
        relay_plan,
    )?;
    bounds.push(quote! {
        #rust_type: ::necrassrs::Resolver<#field_type, C, Output = #return_type>
    });
    let receiver = if relay_plan.is_empty() {
        quote! { object }
    } else {
        quote! { object.as_ref() }
    };
    let resolve_expr = if applied_directives.is_empty() {
        quote! {
            <#rust_type as ::necrassrs::Resolver<#field_type, C>>::resolve(
                #receiver,
                _context,
                args,
            )
            .await?
        }
    } else {
        let inner_body = quote! {
            <#rust_type as ::necrassrs::Resolver<#field_type, C>>::resolve(
                #receiver,
                _context,
                args,
            )
            .await
        };
        let (wrapped, dir_bounds) = crate::directives::wrap_field_with_directives(
            schema,
            applied_directives,
            field_type,
            &return_type,
            false,
            inner_body,
            quote! { &self.directives },
            &quote! { _context },
            &quote! { super::types },
        )?;
        bounds.extend(dir_bounds);
        wrapped
    };
    let bind_object_directives =
        if has_directives && composite_output_name(schema, &field.ty).is_some() {
            quote! { let __object_directives = ::std::sync::Arc::clone(&self.directives); }
        } else {
            quote! {}
        };
    let (input_dir_stmts, input_dir_bounds) = crate::directives::generate_field_input_directives(
        schema,
        config,
        field,
        &quote! { args },
        &quote! { &self.directives },
        &quote! { _context },
        input_objs_with_dirs,
    )?;
    if !input_dir_stmts.is_empty() {
        *object_uses_input_helpers = true;
    }
    bounds.extend(input_dir_bounds);
    let args_decl = if input_dir_stmts.is_empty() {
        quote! {
            let args = super::types::#object_name::#field_name::Args {
                #(#arguments)*
            };
        }
    } else {
        quote! {
            let mut args = super::types::#object_name::#field_name::Args {
                #(#arguments)*
            };
            #input_dir_stmts
        }
    };
    Ok(quote! {
        (#variant_enum::#variant(object), #graphql_field_name) => {
            #args_decl
            let value = #resolve_expr;
            #bind_object_directives
            Ok(#conversion)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn generate_relay_builtin_field_branch(
    schema: &Valid<Schema>,
    graphql_type_name: &str,
    graphql_field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
    variant_enum: &TokenStream,
    variant: &proc_macro2::Ident,
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
) -> Result<TokenStream, CodegenError> {
    if relay_plan.is_page_info(graphql_type_name) {
        let expr = match graphql_field_name {
            "hasPreviousPage" => quote! {
                ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Bool(object.has_previous_page))
            },
            "hasNextPage" => quote! {
                ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Bool(object.has_next_page))
            },
            "startCursor" => quote! {
                match &object.start_cursor {
                    ::core::option::Option::Some(cursor) =>
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(cursor.as_str())),
                    ::core::option::Option::None =>
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                }
            },
            "endCursor" => quote! {
                match &object.end_cursor {
                    ::core::option::Option::Some(cursor) =>
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(cursor.as_str())),
                    ::core::option::Option::None =>
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                }
            },
            _ => unreachable!("validated PageInfo has only the four standard fields"),
        };
        return Ok(quote! {
            (#variant_enum::#variant(object), #graphql_field_name) => Ok(#expr)
        });
    }

    if let Some(edge) = relay_plan.edge(graphql_type_name) {
        return match graphql_field_name {
            "cursor" => Ok(quote! {
                (#variant_enum::#variant(object), "cursor") => Ok(
                    ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(object.cursor.as_str()))
                )
            }),
            "node" => {
                if composite_output_name(schema, &edge.node_ty).is_some() {
                    let wrap_inner = |inner: TokenStream| {
                        if has_directives {
                            quote! {
                                ::necrassrs::ResolvedValue::Object(Box::new(ObjectValue {
                                    inner: #inner,
                                    directives: ::std::sync::Arc::clone(&self.directives),
                                }))
                            }
                        } else {
                            quote! {
                                ::necrassrs::ResolvedValue::Object(Box::new(#inner))
                            }
                        }
                    };
                    let body = match &edge.node_ty {
                        Type::NonNullNamed(_) => wrap_inner(quote! { object.node.clone() }),
                        Type::Named(_) => {
                            let some_branch = wrap_inner(quote! { node.clone() });
                            quote! {
                                match &object.node {
                                    ::core::option::Option::None =>
                                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                                    ::core::option::Option::Some(node) => #some_branch,
                                }
                            }
                        }
                        _ => unreachable!("validated Relay edge node cannot be a list"),
                    };
                    Ok(quote! {
                        (#variant_enum::#variant(object), "node") => Ok(#body)
                    })
                } else {
                    let coordinate = format!("{graphql_type_name}.{graphql_field_name}");
                    let conversion = output_value_ref(
                        schema,
                        &edge.node_ty,
                        &quote! { object.node.as_ref() },
                        &coordinate,
                        &quote! { super::types },
                    )
                    .ok_or_else(|| {
                        CodegenError::new(
                            format!("Unsupported result type at {coordinate}: {}", field.ty),
                            schema,
                            field.ty.inner_named_type().location(),
                        )
                    })?;
                    Ok(quote! {
                        (#variant_enum::#variant(object), "node") => Ok(#conversion)
                    })
                }
            }
            _ => unreachable!("validated Relay edge has only node and cursor"),
        };
    }

    if let Some(conn) = relay_plan.connection(graphql_type_name) {
        let edge_variant = object_variant_ident(&conn.edge_type);
        let page_info_variant = object_variant_ident("PageInfo");
        let wrap_edge = if has_directives {
            quote! {
                ::necrassrs::ResolvedValue::Object(Box::new(ObjectValue {
                    inner: ObjectValueInner::#edge_variant(::std::sync::Arc::clone(edge)),
                    directives: ::std::sync::Arc::clone(&self.directives),
                }))
            }
        } else {
            quote! {
                ::necrassrs::ResolvedValue::Object(Box::new(
                    ObjectValue::#edge_variant(::std::sync::Arc::clone(edge))
                ))
            }
        };
        let wrap_page_info = if has_directives {
            quote! {
                ::necrassrs::ResolvedValue::Object(Box::new(ObjectValue {
                    inner: ObjectValueInner::#page_info_variant(object.page_info.clone()),
                    directives: ::std::sync::Arc::clone(&self.directives),
                }))
            }
        } else {
            quote! {
                ::necrassrs::ResolvedValue::Object(Box::new(
                    ObjectValue::#page_info_variant(object.page_info.clone())
                ))
            }
        };
        return match graphql_field_name {
            "edges" => Ok(quote! {
                (#variant_enum::#variant(object), "edges") => Ok(
                    ::necrassrs::ResolvedValue::List(
                        object.edges.iter().map(|edge| #wrap_edge).collect()
                    )
                )
            }),
            "pageInfo" => Ok(quote! {
                (#variant_enum::#variant(object), "pageInfo") => Ok(#wrap_page_info)
            }),
            _ => unreachable!("validated Relay connection has only edges and pageInfo"),
        };
    }

    unreachable!("only builtin Relay objects call generate_relay_builtin_field_branch")
}

fn generate_object_dispatcher(
    schema: &Valid<Schema>,
    root_types: &[&str],
    config: &crate::directives::DirectiveConfig,
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
    input_objs_with_dirs: &std::collections::BTreeSet<String>,
    input_helper_bounds: &[TokenStream],
) -> Result<(TokenStream, Vec<TokenStream>), CodegenError> {
    let object_names = non_root_object_names(schema, root_types);
    let object_types = object_names
        .iter()
        .map(|name| {
            object_rust_type(
                schema,
                name,
                root_types,
                relay_plan,
                &quote! { super::types },
            )
        })
        .collect::<Result<Vec<_>, CodegenError>>()?;

    if object_names.is_empty() {
        return Ok((quote! {}, Vec::new()));
    }

    let mut bounds = object_types
        .iter()
        .map(|object_type| {
            quote! {
                #object_type: ::core::marker::Send + ::core::marker::Sync + 'static
            }
        })
        .collect::<Vec<_>>();
    let mut object_uses_input_helpers = false;
    let mut branches = Vec::new();
    let use_arc = !relay_plan.is_empty();
    let variant_enum = if has_directives {
        quote! { ObjectValueInner }
    } else {
        quote! { ObjectValue }
    };

    for (graphql_type_name, rust_type) in object_names.iter().zip(&object_types) {
        let object = schema
            .get_object(graphql_type_name)
            .expect("non-root Object type must exist");
        let object_name = format_ident!("r#{}", rust_name(graphql_type_name));
        let variant = object_variant_ident(graphql_type_name);

        for (field_name, field) in &object.fields {
            let graphql_field_name = field_name.as_str();
            let field_name = format_ident!("r#{}", rust_name(graphql_field_name));
            let field_type = quote! { super::fields::#object_name::#field_name };
            let applied_directives = crate::directives::effective_field_directives(
                schema,
                object,
                graphql_field_name,
                field,
                config,
            );
            let branch = if relay_plan.is_builtin_object(graphql_type_name) {
                if !applied_directives.is_empty() {
                    return Err(CodegenError::new(
                        format!(
                            "Runtime directives are not supported on Relay-mapped field `{graphql_type_name}.{graphql_field_name}`"
                        ),
                        schema,
                        field.location(),
                    ));
                }
                generate_relay_builtin_field_branch(
                    schema,
                    graphql_type_name,
                    graphql_field_name,
                    field,
                    &variant_enum,
                    &variant,
                    has_directives,
                    relay_plan,
                )?
            } else if is_stored_field(schema, graphql_type_name, field, root_types) {
                generate_stored_field_branch(
                    schema,
                    graphql_type_name,
                    graphql_field_name,
                    field,
                    &field_name,
                    &field_type,
                    &variant_enum,
                    &variant,
                    &applied_directives,
                    &mut bounds,
                )?
            } else {
                generate_object_resolver_field_branch(
                    schema,
                    root_types,
                    config,
                    has_directives,
                    relay_plan,
                    input_objs_with_dirs,
                    graphql_type_name,
                    rust_type,
                    &object_name,
                    &variant_enum,
                    &variant,
                    graphql_field_name,
                    field,
                    &field_name,
                    &field_type,
                    &applied_directives,
                    &mut bounds,
                    &mut object_uses_input_helpers,
                )?
            };
            branches.push(branch);
        }
    }
    if object_uses_input_helpers {
        bounds.extend(input_helper_bounds.iter().cloned());
    }

    let mut relay_helper_structs = Vec::new();
    for (edge_name, edge_spec) in &relay_plan.edges {
        let edge_struct = relay_edge_struct_ident(edge_name);
        let node_field_ty = if composite_output_name(schema, &edge_spec.node_ty).is_some() {
            match &edge_spec.node_ty {
                Type::NonNullNamed(_) => quote! { #variant_enum },
                Type::Named(_) => quote! { ::core::option::Option<#variant_enum> },
                _ => unreachable!("validated Relay edge node cannot be a list"),
            }
        } else {
            let node_ty = relay_node_output_type(
                schema,
                &edge_spec.node_ty,
                root_types,
                relay_plan,
                &quote! { super::types },
            )?;
            quote! { ::std::sync::Arc<#node_ty> }
        };
        relay_helper_structs.push(quote! {
            #[allow(dead_code, non_camel_case_types)]
            #[derive(Clone)]
            struct #edge_struct {
                cursor: ::std::string::String,
                node: #node_field_ty,
            }
        });
    }
    for (conn_name, conn_spec) in &relay_plan.connections {
        let conn_struct = relay_connection_struct_ident(conn_name);
        let edge_struct = relay_edge_struct_ident(&conn_spec.edge_type);
        relay_helper_structs.push(quote! {
            #[allow(dead_code, non_camel_case_types)]
            #[derive(Clone)]
            struct #conn_struct {
                edges: ::std::vec::Vec<::std::sync::Arc<#edge_struct>>,
                page_info: ::necrassrs::relay::PageInfo,
            }
        });
    }

    let variants = object_names.iter().zip(&object_types).map(|(name, ty)| {
        let variant = object_variant_ident(name);
        if relay_plan.is_page_info(name) {
            quote! { #variant(::necrassrs::relay::PageInfo) }
        } else if relay_plan.edge(name).is_some() {
            let edge_struct = relay_edge_struct_ident(name);
            quote! { #variant(::std::sync::Arc<#edge_struct>) }
        } else if relay_plan.connection(name).is_some() {
            let conn_struct = relay_connection_struct_ident(name);
            quote! { #variant(#conn_struct) }
        } else if use_arc {
            quote! { #variant(::std::sync::Arc<#ty>) }
        } else {
            quote! { #variant(#ty) }
        }
    });
    let type_names = object_names.iter().map(|name| {
        let variant = object_variant_ident(name);
        if has_directives {
            quote! { ObjectValueInner::#variant(_) => #name }
        } else {
            quote! { Self::#variant(_) => #name }
        }
    });
    let clone_derive = if use_arc {
        quote! { #[derive(Clone)] }
    } else {
        quote! {}
    };
    let object_value_decl = if has_directives {
        quote! {
            #(#relay_helper_structs)*
            #[allow(dead_code, non_camel_case_types)]
            #clone_derive
            enum ObjectValueInner {
                #(#variants,)*
            }
            struct ObjectValue {
                inner: ObjectValueInner,
                directives: ::std::sync::Arc<Directives>,
            }
        }
    } else {
        quote! {
            #(#relay_helper_structs)*
            #[allow(dead_code, non_camel_case_types)]
            #clone_derive
            enum ObjectValue {
                #(#variants,)*
            }
        }
    };
    let type_name_match_target = if has_directives {
        quote! { &self.inner }
    } else {
        quote! { self }
    };
    let resolve_match_target = if has_directives {
        quote! { &self.inner }
    } else {
        quote! { self }
    };
    let generated = quote! {
        #object_value_decl

        impl<C> ::necrassrs::ResolvedObject<C>
            for ObjectValue
        where
            C: ::core::marker::Sync,
            #(#bounds,)*
        {
            fn type_name(&self) -> &'static str {
                match #type_name_match_target {
                    #(#type_names,)*
                }
            }

            fn resolve<'a>(
                &'a self,
                context: &'a C,
                coordinate: ::necrassrs::FieldCoordinate<'a>,
                _arguments: &'a ::necrassrs::JsonMap,
            ) -> ::core::pin::Pin<Box<
                dyn ::core::future::Future<
                    Output = ::core::result::Result<
                        ::necrassrs::ResolvedValue<C>,
                        ::necrassrs::ResolverError,
                    >,
                > + ::core::marker::Send + 'a,
            >> {
                Box::pin(async move {
                    let argument_literals = ::necrassrs::ScalarLiteralMap::new();
                    self.resolve_with_literals(
                        context,
                        coordinate,
                        _arguments,
                        &argument_literals,
                    ).await
                })
            }

            fn resolve_with_literals<'a>(
                &'a self,
                context: &'a C,
                coordinate: ::necrassrs::FieldCoordinate<'a>,
                _arguments: &'a ::necrassrs::JsonMap,
                _argument_literals: &'a ::necrassrs::ScalarLiteralMap,
            ) -> ::core::pin::Pin<Box<
                dyn ::core::future::Future<
                    Output = ::core::result::Result<
                        ::necrassrs::ResolvedValue<C>,
                        ::necrassrs::ResolverError,
                    >,
                > + ::core::marker::Send + 'a,
            >> {
                Box::pin(async move {
                    let selection = ::necrassrs::Selection::empty();
                    self.resolve_with_selection(
                        context,
                        coordinate,
                        _arguments,
                        _argument_literals,
                        &selection,
                    ).await
                })
            }

            fn resolve_with_selection<'a>(
                &'a self,
                _context: &'a C,
                coordinate: ::necrassrs::FieldCoordinate<'a>,
                _arguments: &'a ::necrassrs::JsonMap,
                _argument_literals: &'a ::necrassrs::ScalarLiteralMap,
                _selection: &'a ::necrassrs::Selection,
            ) -> ::core::pin::Pin<Box<
                dyn ::core::future::Future<
                    Output = ::core::result::Result<
                        ::necrassrs::ResolvedValue<C>,
                        ::necrassrs::ResolverError,
                    >,
                > + ::core::marker::Send + 'a,
            >> {
                Box::pin(async move {
                    match (#resolve_match_target, coordinate.field) {
                        #(#branches,)*
                        _ => Err(::necrassrs::ResolverError::new(::std::format!(
                            "Unknown field {}.{}",
                            coordinate.parent_type,
                            coordinate.field,
                        ))),
                    }
                })
            }
        }
    };

    Ok((generated, bounds))
}

#[allow(clippy::too_many_arguments)]
fn generate_root_field_branch(
    schema: &Valid<Schema>,
    root: &reed_compiler::schema::ObjectType,
    generic: &proc_macro2::Ident,
    member: &proc_macro2::Ident,
    object_name: &proc_macro2::Ident,
    field_name: &str,
    field: &reed_compiler::ast::FieldDefinition,
    root_types: &[&str],
    config: &crate::directives::DirectiveConfig,
    has_directives: bool,
    relay_plan: &crate::relay::RelayPlan,
    is_subscription: bool,
    input_objs_with_dirs: &std::collections::BTreeSet<String>,
    dispatcher_bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    let type_name = root.name.as_str();
    let method_name = format_ident!("r#{}", rust_name(field_name));
    let field_type = quote! { super::fields::#object_name::#method_name };
    let arguments = build_field_arguments(schema, type_name, field_name, field)?;
    let applied_directives =
        crate::directives::effective_field_directives(schema, root, field_name, field, config);
    let (return_type, conversion) = build_field_return_type_and_conversion(
        schema,
        type_name,
        field_name,
        field,
        root_types,
        has_directives,
        relay_plan,
    )?;
    let (input_dir_stmts, input_dir_bounds) = crate::directives::generate_field_input_directives(
        schema,
        config,
        field,
        &quote! { args },
        &quote! { &self.directives },
        &quote! { context },
        input_objs_with_dirs,
    )?;
    dispatcher_bounds.extend(input_dir_bounds);
    let args_decl = if input_dir_stmts.is_empty() {
        quote! {
            let args = super::types::#object_name::#method_name::Args {
                #(#arguments)*
            };
        }
    } else {
        quote! {
            let mut args = super::types::#object_name::#method_name::Args {
                #(#arguments)*
            };
            #input_dir_stmts
        }
    };
    let bind_object_directives =
        if has_directives && composite_output_name(schema, &field.ty).is_some() {
            quote! { let __object_directives = ::std::sync::Arc::clone(&self.directives); }
        } else {
            quote! {}
        };
    let trait_path = if is_subscription {
        quote! { ::necrassrs::Subscriber }
    } else {
        quote! { ::necrassrs::Resolver }
    };
    dispatcher_bounds.push(quote! {
        #generic: #trait_path<#field_type, C, Output = #return_type>
    });
    let call_expr = if applied_directives.is_empty() {
        quote! {
            <#generic as #trait_path<#field_type, C>>::resolve(
                &self.#member,
                context,
                args,
            )
            .await?
        }
    } else {
        let inner_body = quote! {
            <#generic as #trait_path<#field_type, C>>::resolve(
                root,
                context,
                args,
            )
            .await
        };
        let (wrapped, dir_bounds) = crate::directives::wrap_field_with_directives(
            schema,
            &applied_directives,
            &field_type,
            &return_type,
            is_subscription,
            inner_body,
            quote! { &self.directives },
            &quote! { context },
            &quote! { super::types },
        )?;
        dispatcher_bounds.extend(dir_bounds);
        quote! {
            {
                let root = &self.#member;
                #wrapped
            }
        }
    };
    if is_subscription {
        Ok(quote! {
            (#type_name, #field_name) => {
                #args_decl
                let source = #call_expr;
                #bind_object_directives
                Ok(source.map_values(move |value| #conversion))
            }
        })
    } else {
        Ok(quote! {
            (#type_name, #field_name) => {
                #args_decl
                let value = #call_expr;
                #bind_object_directives
                Ok(#conversion)
            }
        })
    }
}

fn generate_custom_scalar_validators(schema: &Valid<Schema>) -> (TokenStream, TokenStream) {
    let mut variable_branches = Vec::new();
    let mut literal_branches = Vec::new();
    for (name, definition) in &schema.types {
        let ExtendedType::Scalar(scalar) = definition else {
            continue;
        };
        if scalar.is_built_in() {
            continue;
        }
        let scalar_name = name.as_str();
        let scalar_type = custom_scalar_type(name);
        variable_branches.push(quote! {
            #scalar_name => {
                <#scalar_type as ::necrassrs::Scalar>::parse_value(value).map(|_| ())
            }
        });
        literal_branches.push(quote! {
            #scalar_name => {
                <#scalar_type as ::necrassrs::Scalar>::parse_literal(value).map(|_| ())
            }
        });
    }
    let variable_validation = if variable_branches.is_empty() {
        quote! { Ok(()) }
    } else {
        quote! {
            match scalar_name {
                #(#variable_branches,)*
                _ => Ok(()),
            }
        }
    };
    let literal_validation = if literal_branches.is_empty() {
        quote! { Ok(()) }
    } else {
        quote! {
            match scalar_name {
                #(#literal_branches,)*
                _ => Ok(()),
            }
        }
    };
    (variable_validation, literal_validation)
}

fn generate_directives_and_dispatcher_structs(
    has_directives: bool,
    runtime_directives: &[crate::directives::RuntimeDirective],
    root_generics: &[&proc_macro2::Ident],
    root_members: &[&proc_macro2::Ident],
) -> (TokenStream, TokenStream) {
    if !has_directives {
        return (
            quote! {},
            quote! {
                pub struct SchemaDispatcher<#(#root_generics),*> {
                    #(#root_members: #root_generics,)*
                }

                impl<#(#root_generics),*> SchemaDispatcher<#(#root_generics),*> {
                    pub fn new(#(#root_members: #root_generics),*) -> Self {
                        Self { #(#root_members,)* }
                    }
                }
            },
        );
    }
    let directive_fields = runtime_directives.iter().map(|d| {
        let field = format_ident!("r#{}", rust_name(&d.sdl_name));
        let ty = format_ident!("r#{}", d.struct_name);
        quote! { pub #field: crate::resolvers::directives::#ty, }
    });
    let directives_struct = quote! {
        #[allow(non_snake_case)]
        pub struct Directives {
            #(#directive_fields)*
        }
    };
    let dispatcher_struct = quote! {
        pub struct SchemaDispatcher<#(#root_generics),*> {
            #(#root_members: #root_generics,)*
            directives: ::std::sync::Arc<Directives>,
        }

        impl<#(#root_generics),*> SchemaDispatcher<#(#root_generics),*> {
            pub fn new(#(#root_members: #root_generics,)* directives: Directives) -> Self {
                Self {
                    #(#root_members,)*
                    directives: ::std::sync::Arc::new(directives),
                }
            }
        }
    };
    (directives_struct, dispatcher_struct)
}

fn generate_dispatch(
    schema: &Valid<Schema>,
    config: &crate::directives::DirectiveConfig,
    runtime_directives: &[crate::directives::RuntimeDirective],
    relay_plan: &crate::relay::RelayPlan,
) -> Result<impl quote::ToTokens, CodegenError> {
    let has_directives = !runtime_directives.is_empty();
    let input_objs_with_dirs = crate::directives::input_objects_with_directives(schema, config);
    let (input_directive_helpers, input_helper_bounds) =
        crate::directives::generate_input_directive_helpers(schema, config, &input_objs_with_dirs)?;
    let query = schema
        .schema_definition
        .query
        .as_ref()
        .and_then(|name| schema.get_object(name.as_str()))
        .ok_or_else(|| {
            CodegenError::new(
                "A query root object is required",
                schema,
                schema.schema_definition.location(),
            )
        })?;
    let mutation = schema
        .schema_definition
        .mutation
        .as_ref()
        .and_then(|name| schema.get_object(name.as_str()));
    let subscription = schema
        .schema_definition
        .subscription
        .as_ref()
        .and_then(|name| schema.get_object(name.as_str()));
    let mut roots = vec![(query, format_ident!("Q"), format_ident!("query"))];
    if let Some(mutation) = mutation {
        roots.push((mutation, format_ident!("M"), format_ident!("mutation")));
    }
    if let Some(subscription) = subscription {
        roots.push((
            subscription,
            format_ident!("S"),
            format_ident!("subscription"),
        ));
    }
    let root_types = roots
        .iter()
        .map(|(root, _, _)| root.name.as_str())
        .collect::<Vec<_>>();
    let (object_dispatcher, object_bounds) = generate_object_dispatcher(
        schema,
        &root_types,
        config,
        has_directives,
        relay_plan,
        &input_objs_with_dirs,
        &input_helper_bounds,
    )?;
    let mut branches = Vec::new();
    let mut source_branches = Vec::new();
    let mut dispatcher_bounds = object_bounds;
    if !input_helper_bounds.is_empty() {
        dispatcher_bounds.extend(input_helper_bounds.iter().cloned());
    }
    for (root, generic, member) in &roots {
        let type_name = root.name.as_str();
        let object_name = format_ident!("r#{}", rust_name(type_name));
        let resolver_name = format_ident!("{}Resolver", rust_name(type_name));
        dispatcher_bounds.push(quote! {
            #generic: super::resolvers::#resolver_name<C>
        });
        let is_subscription =
            subscription.is_some_and(|subscription| subscription.name.as_str() == type_name);

        for (field_name, field) in &root.fields {
            let branch = generate_root_field_branch(
                schema,
                root,
                generic,
                member,
                &object_name,
                field_name.as_str(),
                field,
                &root_types,
                config,
                has_directives,
                relay_plan,
                is_subscription,
                &input_objs_with_dirs,
                &mut dispatcher_bounds,
            )?;
            if is_subscription {
                source_branches.push(branch);
            } else {
                branches.push(branch);
            }
        }
    }

    let root_generics = roots
        .iter()
        .map(|(_, generic, _)| generic)
        .collect::<Vec<_>>();
    let root_members = roots
        .iter()
        .map(|(_, _, member)| member)
        .collect::<Vec<_>>();
    let root_sync_bounds = root_generics
        .iter()
        .map(|generic| quote! { #generic: ::core::marker::Sync });
    let dispatcher_types = root_generics.clone();
    let (scalar_variable_validation, scalar_literal_validation) =
        generate_custom_scalar_validators(schema);
    let source_dispatch = subscription.map(|_| {
        quote! {
            fn resolve_event_stream<'stream, 'call>(
                &'stream self,
                context: &'stream C,
                coordinate: ::necrassrs::FieldCoordinate<'call>,
                _arguments: &'call ::necrassrs::JsonMap,
                _argument_literals: &'call ::necrassrs::ScalarLiteralMap,
            ) -> impl ::core::future::Future<
                Output = ::core::result::Result<
                    ::necrassrs::SourceStream<'stream, ::necrassrs::ResolvedValue<C>>,
                    ::necrassrs::ResolverError,
                >,
            > + ::core::marker::Send + 'call
            where
                'stream: 'call,
            {
                async move {
                    let selection = ::necrassrs::Selection::empty();
                    self.resolve_event_stream_with_selection(
                        context,
                        coordinate,
                        _arguments,
                        _argument_literals,
                        &selection,
                    ).await
                }
            }

            fn resolve_event_stream_with_selection<'stream, 'call>(
                &'stream self,
                context: &'stream C,
                coordinate: ::necrassrs::FieldCoordinate<'call>,
                _arguments: &'call ::necrassrs::JsonMap,
                _argument_literals: &'call ::necrassrs::ScalarLiteralMap,
                _selection: &'call ::necrassrs::Selection,
            ) -> impl ::core::future::Future<
                Output = ::core::result::Result<
                    ::necrassrs::SourceStream<'stream, ::necrassrs::ResolvedValue<C>>,
                    ::necrassrs::ResolverError,
                >,
            > + ::core::marker::Send + 'call
            where
                'stream: 'call,
            {
                async move {
                    match (coordinate.parent_type, coordinate.field) {
                        #(#source_branches,)*
                        _ => Err(::necrassrs::ResolverError::new(::std::format!(
                            "Unknown subscription field {}.{}",
                            coordinate.parent_type,
                            coordinate.field,
                        ))),
                    }
                }
            }
        }
    });
    let (directives_struct, dispatcher_struct_and_new) = generate_directives_and_dispatcher_structs(
        has_directives,
        runtime_directives,
        &root_generics,
        &root_members,
    );
    Ok(quote! {
        pub mod dispatch {
            #directives_struct
            #input_directive_helpers
            #object_dispatcher

            #dispatcher_struct_and_new

            impl<C, #(#dispatcher_types),*> ::necrassrs::Dispatcher<C>
                for SchemaDispatcher<#(#root_generics),*>
            where
                C: ::core::marker::Sync,
                #(#root_sync_bounds,)*
                #(#dispatcher_bounds,)*
            {
                fn validate_custom_scalar_variable(
                    &self,
                    scalar_name: &str,
                    value: &::necrassrs::JsonValue,
                ) -> ::core::result::Result<(), ::necrassrs::ScalarError> {
                    let _ = (scalar_name, value);
                    #scalar_variable_validation
                }

                fn validate_custom_scalar_literal(
                    &self,
                    scalar_name: &str,
                    value: &::necrassrs::ScalarLiteral,
                ) -> ::core::result::Result<(), ::necrassrs::ScalarError> {
                    let _ = (scalar_name, value);
                    #scalar_literal_validation
                }

                async fn resolve<'a>(
                    &'a self,
                    context: &'a C,
                    coordinate: ::necrassrs::FieldCoordinate<'a>,
                    _arguments: &'a ::necrassrs::JsonMap,
                ) -> ::core::result::Result<
                    ::necrassrs::ResolvedValue<C>,
                    ::necrassrs::ResolverError,
                > {
                    let argument_literals = ::necrassrs::ScalarLiteralMap::new();
                    self.resolve_with_literals(
                        context,
                        coordinate,
                        _arguments,
                        &argument_literals,
                    ).await
                }

                async fn resolve_with_literals<'a>(
                    &'a self,
                    context: &'a C,
                    coordinate: ::necrassrs::FieldCoordinate<'a>,
                    _arguments: &'a ::necrassrs::JsonMap,
                    _argument_literals: &'a ::necrassrs::ScalarLiteralMap,
                ) -> ::core::result::Result<
                    ::necrassrs::ResolvedValue<C>,
                    ::necrassrs::ResolverError,
                > {
                    let selection = ::necrassrs::Selection::empty();
                    self.resolve_with_selection(
                        context,
                        coordinate,
                        _arguments,
                        _argument_literals,
                        &selection,
                    ).await
                }

                async fn resolve_with_selection<'a>(
                    &'a self,
                    context: &'a C,
                    coordinate: ::necrassrs::FieldCoordinate<'a>,
                    _arguments: &'a ::necrassrs::JsonMap,
                    _argument_literals: &'a ::necrassrs::ScalarLiteralMap,
                    _selection: &'a ::necrassrs::Selection,
                ) -> ::core::result::Result<
                    ::necrassrs::ResolvedValue<C>,
                    ::necrassrs::ResolverError,
                > {
                    match (coordinate.parent_type, coordinate.field) {
                        #(#branches,)*
                        _ => Err(::necrassrs::ResolverError::new(::std::format!(
                            "Unknown field {}.{}", coordinate.parent_type, coordinate.field,
                        ))),
                    }
                }

                #source_dispatch
            }
        }
    })
}

pub(crate) fn resolver_return_type(
    schema: &Schema,
    type_name: &str,
    field_name: &str,
    ty: &Type,
    types_path: &TokenStream,
) -> Result<TokenStream, CodegenError> {
    output_type(schema, ty, types_path).ok_or_else(|| {
        CodegenError::new(
            format!("Unsupported return type at {type_name}.{field_name}: {ty}"),
            schema,
            ty.inner_named_type().location(),
        )
    })
}

pub(crate) fn rust_name(name: &str) -> String {
    if name.starts_with('_') || matches!(name, "self" | "Self" | "super" | "crate") {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

#[derive(Debug, miette::Diagnostic)]
/// An unsupported schema feature, with source location when available.
///
/// Implements [`miette::Diagnostic`] for rendering annotated diagnostics.
pub struct CodegenError {
    message: String,
    #[source_code]
    source: Option<miette::NamedSource<String>>,
    #[label("{message}")]
    span: Option<miette::SourceSpan>,
}

impl CodegenError {
    pub(crate) fn new(
        message: impl Into<String>,
        schema: &Schema,
        location: Option<SourceSpan>,
    ) -> Self {
        let (source, span) = location
            .and_then(|location| {
                let source = schema.sources.get(&location.file_id())?;
                Some((
                    miette::NamedSource::new(
                        source.path().to_string_lossy(),
                        source.source_text().to_owned(),
                    ),
                    (location.offset(), location.node_len()).into(),
                ))
            })
            .unzip();
        Self {
            message: message.into(),
            source,
            span,
        }
    }
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodegenError {}

fn output_type(schema: &Schema, ty: &Type, types_path: &TokenStream) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => named_type(schema, name, types_path),
        Type::Named(name) => {
            let inner = named_type(schema, name, types_path)?;
            Some(quote! { ::core::option::Option<#inner> })
        }
        Type::NonNullList(item) => {
            let item = output_type(schema, item, types_path)?;
            Some(quote! { ::std::vec::Vec<#item> })
        }
        Type::List(item) => {
            let item = output_type(schema, item, types_path)?;
            Some(quote! { ::core::option::Option<::std::vec::Vec<#item>> })
        }
    }
}

pub(crate) fn input_type(
    schema: &Schema,
    ty: &Type,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => named_type(schema, name, types_path),
        Type::Named(name) => {
            let inner = named_type(schema, name, types_path)?;
            Some(quote! { ::necrassrs::GraphQLInput<#inner> })
        }
        Type::NonNullList(item) => {
            let item = input_list_item_type(schema, item, types_path)?;
            Some(quote! { ::std::vec::Vec<#item> })
        }
        Type::List(item) => {
            let item = input_list_item_type(schema, item, types_path)?;
            Some(quote! {
                ::necrassrs::GraphQLInput<::std::vec::Vec<#item>>
            })
        }
    }
}

fn input_list_item_type(
    schema: &Schema,
    ty: &Type,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => named_type(schema, name, types_path),
        Type::Named(name) => {
            let inner = named_type(schema, name, types_path)?;
            Some(quote! { ::core::option::Option<#inner> })
        }
        Type::NonNullList(item) => {
            let item = input_list_item_type(schema, item, types_path)?;
            Some(quote! { ::std::vec::Vec<#item> })
        }
        Type::List(item) => {
            let item = input_list_item_type(schema, item, types_path)?;
            Some(quote! {
                ::core::option::Option<::std::vec::Vec<#item>>
            })
        }
    }
}

fn argument_value(
    schema: &Schema,
    ty: &Type,
    name: &str,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    let lookup = quote! {
        _arguments.get(#name)
    };
    let literal = quote! {
        _argument_literals.get(#name)
    };

    input_position_value(schema, ty, &lookup, &literal, coordinate, types_path)
}

fn list_value(
    schema: &Schema,
    item: &Type,
    value: &TokenStream,
    literal: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    let item = list_item_value(
        schema,
        item,
        &quote! { item },
        &quote! { literal },
        coordinate,
        types_path,
    )?;
    let message = format!("Expected a List argument at {coordinate}");
    Some(quote! {
        (#value).as_array()
            .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let literal = match #literal {
                    Some(::necrassrs::ScalarLiteral::Variable(_)) => #literal,
                    Some(::necrassrs::ScalarLiteral::List(items)) => {
                        items.get(index).map(|value| value.as_ref())
                    }
                    Some(literal) => Some(literal),
                    None => None,
                };
                let _ = literal;
                Ok(#item)
            })
            .collect::<::core::result::Result<
                ::std::vec::Vec<_>,
                ::necrassrs::ResolverError,
            >>()?
    })
}

fn list_item_value(
    schema: &Schema,
    ty: &Type,
    value: &TokenStream,
    literal: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(type_name) => {
            named_input_value(schema, type_name, value, literal, coordinate, types_path)
        }
        Type::Named(type_name) => {
            let inner =
                named_input_value(schema, type_name, value, literal, coordinate, types_path)?;
            Some(quote! {
                if (#value).is_null() {
                    None
                } else {
                    Some(#inner)
                }
            })
        }
        Type::NonNullList(item) => list_value(schema, item, value, literal, coordinate, types_path),
        Type::List(item) => {
            let inner = list_value(schema, item, value, literal, coordinate, types_path)?;
            Some(quote! {
                if (#value).is_null() {
                    None
                } else {
                    Some(#inner)
                }
            })
        }
    }
}

fn named_input_value(
    schema: &Schema,
    type_name: &NamedType,
    value: &TokenStream,
    literal: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    let message = format!("Expected a {type_name} argument at {coordinate}");
    match type_name.as_str() {
        "Int" => Some(quote! {
            (#value).as_i64()
                .and_then(|value| {
                    <::core::primitive::i32 as ::core::convert::TryFrom<::core::primitive::i64>>::try_from(value).ok()
                })
                .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
        }),
        "Float" => Some(quote! {
            (#value).as_f64()
                .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
        }),
        "String" => Some(quote! {
            (#value).as_str()
                .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
                .to_owned()
        }),
        "Boolean" => Some(quote! {
            (#value).as_bool()
                .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
        }),
        "ID" => Some(quote! {
            {
                let value = #value;
                value.as_str()
                    .map(::std::borrow::ToOwned::to_owned)
                    .or_else(|| {
                        value.as_i64().map(|value| value.to_string())
                    })
                    .or_else(|| value.as_u64().map(|value| value.to_string()))
                    .map(::necrassrs::Id::from)
                    .ok_or_else(|| ::necrassrs::ResolverError::new(#message))?
            }
        }),
        _ => match schema.types.get(type_name)? {
            ExtendedType::Enum(enum_type) => {
                let enum_name = format_ident!("r#{}", rust_name(type_name.as_str()));
                let (values, variants): (Vec<_>, Vec<_>) = enum_type
                    .values
                    .keys()
                    .map(|value| {
                        (
                            value.as_str(),
                            format_ident!("r#{}", rust_name(value.as_str())),
                        )
                    })
                    .unzip();

                Some(quote! {
                    match (#value).as_str() {
                        #(Some(#values) => #types_path::#enum_name::#variants,)*
                        _ => return Err(::necrassrs::ResolverError::new(#message)),
                    }
                })
            }

            ExtendedType::InputObject(_) => {
                let name = format_ident!("r#{}", rust_name(type_name.as_str()));

                Some(quote! {
                    #types_path::#name::_from_graphql_value_with_literal(#value, #literal)?
                })
            }

            ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {
                let scalar = custom_scalar_type(type_name);

                Some(quote! {
                    match #literal {
                        Some(::necrassrs::ScalarLiteral::Variable(_)) | None => {
                            <#scalar as ::necrassrs::Scalar>::parse_value(#value)?
                        }
                        Some(literal) => {
                            <#scalar as ::necrassrs::Scalar>::parse_literal(literal)?
                        }
                    }
                })
            }

            _ => None,
        },
    }
}

fn named_output_value(
    schema: &Schema,
    type_name: &NamedType,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match type_name.as_str() {
        "String" | "Int" | "Boolean" => Some(quote! {
            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(#value))
        }),
        "Float" => {
            let message = format!("Expected a finite Float result at {coordinate}");

            Some(quote! {
                {
                    let value: ::core::primitive::f64 = #value;

                    if !value.is_finite() {
                        ::necrassrs::ResolvedValue::Error(::necrassrs::ResolverError::new(#message))
                    } else {
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(value))
                    }
                }
            })
        }
        "ID" => Some(quote! {
            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from((#value).as_str()))
        }),
        _ => match schema.types.get(type_name)? {
            ExtendedType::Enum(enum_type) => {
                let enum_name = format_ident!("r#{}", rust_name(type_name.as_str()));
                let arms = enum_type.values.keys().map(|name| {
                    let graphql_name = name.as_str();
                    let variant = format_ident!("r#{}", rust_name(graphql_name));

                    quote! {
                        #types_path::#enum_name::#variant =>
                            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(#graphql_name)),
                    }
                });

                Some(quote! {
                    match #value {
                        #(#arms)*
                    }
                })
            }
            ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {
                let scalar = custom_scalar_type(type_name);

                Some(quote! {
                    match <#scalar as ::necrassrs::Scalar>::serialize(&#value) {
                        Ok(value) => ::necrassrs::ResolvedValue::Json(value),
                        Err(error) => ::necrassrs::ResolvedValue::Error(error),
                    }
                })
            }
            _ => None,
        },
    }
}

fn input_position_value(
    schema: &Schema,
    ty: &Type,
    lookup: &TokenStream,
    literal: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(type_name) => {
            let message = format!("Expected a {type_name} argument at {coordinate}");

            let value = quote! {
                (#lookup)
                    .ok_or_else(|| {
                        ::necrassrs::ResolverError::new(#message)
                    })?
            };

            named_input_value(schema, type_name, &value, literal, coordinate, types_path)
        }

        Type::Named(type_name) => {
            let value = named_input_value(
                schema,
                type_name,
                &quote! { value },
                literal,
                coordinate,
                types_path,
            )?;

            Some(nullable_input(lookup, &value))
        }

        Type::NonNullList(item) => {
            let message = format!("Expected a List argument at {coordinate}");

            let value = quote! {
                (#lookup)
                    .ok_or_else(|| {
                        ::necrassrs::ResolverError::new(#message)
                    })?
            };

            list_value(schema, item, &value, literal, coordinate, types_path)
        }

        Type::List(item) => {
            let value = list_value(
                schema,
                item,
                &quote! { value },
                literal,
                coordinate,
                types_path,
            )?;

            Some(nullable_input(lookup, &value))
        }
    }
}

fn nullable_input(lookup: &TokenStream, value: &TokenStream) -> TokenStream {
    quote! {
        match #lookup {
            None => ::necrassrs::GraphQLInput::Undefined,

            Some(value) if value.is_null() => {
                ::necrassrs::GraphQLInput::Null
            }

            Some(value) => {
                ::necrassrs::GraphQLInput::Value(#value)
            }
        }
    }
}

fn named_type(schema: &Schema, name: &NamedType, types_path: &TokenStream) -> Option<TokenStream> {
    match name.as_str() {
        "Int" => Some(quote! { ::core::primitive::i32 }),
        "Float" => Some(quote! { ::core::primitive::f64 }),
        "String" => Some(quote! { ::std::string::String }),
        "Boolean" => Some(quote! { ::core::primitive::bool }),
        "ID" => Some(quote! { ::necrassrs::Id }),
        _ => match schema.types.get(name) {
            Some(ExtendedType::Enum(_)) | Some(ExtendedType::InputObject(_)) => {
                let name = format_ident!("r#{}", rust_name(name.as_str()));
                Some(quote! { #types_path::#name })
            }
            Some(ExtendedType::Scalar(scalar)) if !scalar.is_built_in() => {
                Some(custom_scalar_type(name))
            }
            _ => None,
        },
    }
}

fn custom_scalar_type(name: &NamedType) -> TokenStream {
    let name = format_ident!("r#{}", rust_name(name.as_str()));
    quote! { crate::resolvers::#name }
}

fn output_value(
    schema: &Schema,
    ty: &Type,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => named_output_value(schema, name, value, coordinate, types_path),
        Type::Named(name) => {
            let inner =
                named_output_value(schema, name, &quote! { value }, coordinate, types_path)?;

            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => #inner,
                }
            })
        }
        Type::NonNullList(item) => output_list_value(schema, item, value, coordinate, types_path),
        Type::List(item) => {
            let inner = output_list_value(schema, item, &quote! { value }, coordinate, types_path)?;

            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => #inner,
                }
            })
        }
    }
}

fn output_list_value(
    schema: &Schema,
    item: &Type,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    let converted_item = output_value(schema, item, &quote! { item }, coordinate, types_path)?;

    Some(quote! {
        {
            let mut items = ::std::vec::Vec::new();

            for item in #value {
                items.push(#converted_item);
            }

            ::necrassrs::ResolvedValue::List(items)
        }
    })
}

fn named_output_value_ref(
    schema: &Schema,
    type_name: &NamedType,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match type_name.as_str() {
        "String" => Some(quote! {
            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from((#value).as_str()))
        }),
        "Int" | "Boolean" => Some(quote! {
            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(*(#value)))
        }),
        "Float" => {
            let message = format!("Expected a finite Float result at {coordinate}");

            Some(quote! {
                {
                    let value: ::core::primitive::f64 = *(#value);

                    if !value.is_finite() {
                        ::necrassrs::ResolvedValue::Error(::necrassrs::ResolverError::new(#message))
                    } else {
                        ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(value))
                    }
                }
            })
        }
        "ID" => Some(quote! {
            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from((#value).as_str()))
        }),
        _ => match schema.types.get(type_name)? {
            ExtendedType::Enum(enum_type) => {
                let enum_name = format_ident!("r#{}", rust_name(type_name.as_str()));
                let arms = enum_type.values.keys().map(|name| {
                    let graphql_name = name.as_str();
                    let variant = format_ident!("r#{}", rust_name(graphql_name));

                    quote! {
                        #types_path::#enum_name::#variant =>
                            ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::from(#graphql_name)),
                    }
                });

                Some(quote! {
                    match #value {
                        #(#arms)*
                    }
                })
            }
            ExtendedType::Scalar(scalar) if !scalar.is_built_in() => {
                let scalar = custom_scalar_type(type_name);

                Some(quote! {
                    match <#scalar as ::necrassrs::Scalar>::serialize(#value) {
                        Ok(value) => ::necrassrs::ResolvedValue::Json(value),
                        Err(error) => ::necrassrs::ResolvedValue::Error(error),
                    }
                })
            }
            _ => None,
        },
    }
}

fn output_value_ref(
    schema: &Schema,
    ty: &Type,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    match ty {
        Type::NonNullNamed(name) => {
            named_output_value_ref(schema, name, value, coordinate, types_path)
        }
        Type::Named(name) => {
            let inner =
                named_output_value_ref(schema, name, &quote! { value }, coordinate, types_path)?;

            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => #inner,
                }
            })
        }
        Type::NonNullList(item) => {
            output_list_value_ref(schema, item, value, coordinate, types_path)
        }
        Type::List(item) => {
            let inner =
                output_list_value_ref(schema, item, &quote! { value }, coordinate, types_path)?;

            Some(quote! {
                match #value {
                    None => ::necrassrs::ResolvedValue::Json(::necrassrs::JsonValue::Null),
                    Some(value) => #inner,
                }
            })
        }
    }
}

fn output_list_value_ref(
    schema: &Schema,
    item: &Type,
    value: &TokenStream,
    coordinate: &str,
    types_path: &TokenStream,
) -> Option<TokenStream> {
    let converted_item = output_value_ref(schema, item, &quote! { item }, coordinate, types_path)?;

    Some(quote! {
        {
            let mut items = ::std::vec::Vec::new();

            for item in #value {
                items.push(#converted_item);
            }

            ::necrassrs::ResolvedValue::List(items)
        }
    })
}

#[cfg(test)]
mod test {
    use miette::Diagnostic;
    use quote::{ToTokens, quote};
    use reed_compiler::Schema;

    fn normalize_type(tokens: proc_macro2::TokenStream) -> String {
        syn::parse2::<syn::Type>(tokens)
            .expect("generated type must be valid Rust")
            .to_token_stream()
            .to_string()
    }

    #[test]
    fn boxed_input_fields_ignore_non_recursive_references() {
        assert_boxed_input_fields("type Query { next: Query }", &[]);
        assert_boxed_input_fields(
            r#"
                enum Status { OPEN CLOSED }
                input Leaf { name: String! }
                input Root { child: Leaf! optional: Leaf status: Status count: Int }
                type Query { inspect(input: Root): String }
            "#,
            &[],
        );
    }

    #[test]
    fn boxed_input_fields_include_all_nullable_self_edges_regardless_of_defaults() {
        assert_boxed_input_fields(
            r#"
                input Node {
                    next: Node = { next: null }
                    other: Node
                    name: String
                }
                type Query { inspect(input: Node): String }
            "#,
            &[("Node", "next"), ("Node", "other")],
        );
    }

    #[test]
    fn boxed_input_fields_use_non_null_edges_for_component_analysis() {
        assert_boxed_input_fields(
            r#"
                input A { b: B! }
                input B { c: C! }
                input C { a: A }
                type Query { inspect(input: A): String }
            "#,
            &[("C", "a")],
        );
    }

    #[test]
    fn boxed_input_fields_exclude_edges_between_distinct_components() {
        assert_boxed_input_fields(
            r#"
                input A { b: B otherB: B d: D }
                input B { a: A }
                input C { d: D! }
                input D { c: C }
                type Query { inspect(input: A): String }
            "#,
            &[("A", "b"), ("A", "otherB"), ("B", "a"), ("D", "c")],
        );
    }

    #[test]
    fn boxed_input_fields_exclude_all_list_edges_from_component_analysis() {
        assert_boxed_input_fields(
            r#"
                input Node {
                    nullable: [Node]
                    requiredItems: [Node!]
                    required: [Node]!
                    requiredBoth: [Node!]!
                    nested: [[Node!]!]!
                }
                input A { bs: [B]! }
                input B { a: A }
                input C { d: D! }
                input D { cs: [[C!]!]! }
                type Query { inspect(node: Node, a: A, c: C): String }
            "#,
            &[],
        );
    }

    #[test]
    fn boxed_input_fields_use_original_one_of_member_nullability() {
        assert_boxed_input_fields(
            r#"
                input Choice @oneOf {
                    number: Int
                    next: Choice
                    holder: Holder
                    children: [Choice]
                }
                input Holder { choice: Choice! }
                type Query { inspect(input: Choice): String }
            "#,
            &[("Choice", "next"), ("Choice", "holder")],
        );
    }

    #[test]
    fn boxed_input_fields_preserve_graphql_names() {
        assert_boxed_input_fields(
            r#"
                input self { type: self Type: self _type: self }
                type Query { inspect(input: self): String }
            "#,
            &[("self", "type"), ("self", "Type"), ("self", "_type")],
        );
    }

    fn assert_boxed_input_fields(source: &str, expected: &[(&str, &str)]) {
        let schema = Schema::parse_and_validate(source, "schema.graphql")
            .expect("boxing analysis fixtures must be valid schemas");
        let mut actual: Vec<_> = super::boxed_input_fields(&schema)
            .into_iter()
            .map(|(ty, field)| (ty.as_str().to_owned(), field.as_str().to_owned()))
            .collect();
        let mut expected: Vec<_> = expected
            .iter()
            .map(|(ty, field)| ((*ty).to_owned(), (*field).to_owned()))
            .collect();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn kosaraju_partitions_directed_graphs() {
        let cases = [
            ("empty", vec![], vec![]),
            (
                "isolated vertices",
                vec![vec![], vec![], vec![]],
                vec![vec![0], vec![1], vec![2]],
            ),
            ("self loops", vec![vec![0], vec![1]], vec![vec![0], vec![1]]),
            (
                "one-way chain",
                vec![vec![1], vec![2], vec![]],
                vec![vec![0], vec![1], vec![2]],
            ),
            (
                "cycle",
                vec![vec![1], vec![2], vec![0]],
                vec![vec![0, 1, 2]],
            ),
            (
                "cycles joined by one-way edges",
                vec![vec![1], vec![0, 2], vec![3], vec![2, 4], vec![]],
                vec![vec![0, 1], vec![2, 3], vec![4]],
            ),
            (
                "disconnected cycles and duplicate edges",
                vec![vec![1, 1], vec![0], vec![3], vec![2], vec![]],
                vec![vec![0, 1], vec![2, 3], vec![4]],
            ),
            (
                "sibling edges require DFS completion order",
                vec![vec![1, 2], vec![2], vec![]],
                vec![vec![0], vec![1], vec![2]],
            ),
            (
                "connected cycles form one component",
                vec![vec![1], vec![0, 2], vec![3], vec![2, 0]],
                vec![vec![0, 1, 2, 3]],
            ),
        ];
        for (case, graph, expected) in cases {
            assert_scc_partition(case, &graph, expected);
        }
    }

    #[test]
    fn kosaraju_partition_is_independent_of_vertex_and_neighbor_order() {
        let graph = vec![vec![1, 2], vec![0, 3], vec![3], vec![2, 4], vec![]];
        assert_scc_partition("original", &graph, vec![vec![0, 1], vec![2, 3], vec![4]]);
        let mut reordered = graph.clone();
        for neighbors in &mut reordered {
            neighbors.reverse();
        }
        assert_scc_partition(
            "reversed neighbors",
            &reordered,
            vec![vec![0, 1], vec![2, 3], vec![4]],
        );

        let permutation = [2, 4, 0, 3, 1];
        let mut renamed = vec![Vec::new(); graph.len()];
        for (node, neighbors) in graph.iter().enumerate() {
            renamed[permutation[node]] = neighbors
                .iter()
                .map(|&neighbor| permutation[neighbor])
                .collect();
        }
        assert_scc_partition(
            "renamed vertices",
            &renamed,
            vec![vec![2, 4], vec![0, 3], vec![1]],
        );
    }

    fn assert_scc_partition(case: &str, graph: &[Vec<usize>], mut expected: Vec<Vec<usize>>) {
        let components = super::kosaraju(graph);
        assert_eq!(
            components.len(),
            graph.len(),
            "{case}: every vertex needs a component"
        );
        let mut groups = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (node, component) in components.into_iter().enumerate() {
            groups.entry(component).or_default().push(node);
        }
        let mut actual: Vec<_> = groups.into_values().collect();
        actual.sort_unstable();
        for group in &mut expected {
            group.sort_unstable();
        }
        expected.sort_unstable();
        assert_eq!(actual, expected, "{case}");
    }

    #[test]
    fn kosaraju_handles_deep_graphs_without_recursion() {
        const CHILD_ENV: &str = "NECRASSRS_KOSARAJU_DEEP_GRAPH_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "codegen::test::kosaraju_handles_deep_graphs_without_recursion",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "deep graph analysis failed ({})\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        const NODES: usize = 100_000;
        let mut graph: Vec<Vec<usize>> = (0..NODES)
            .map(|node| {
                if node + 1 < NODES {
                    vec![node + 1]
                } else {
                    vec![]
                }
            })
            .collect();
        let mut components = super::kosaraju(&graph);
        assert_eq!(components.len(), NODES);
        components.sort_unstable();
        components.dedup();
        assert_eq!(components.len(), NODES, "a chain has no shared components");

        graph[NODES - 1].push(0);
        let components = super::kosaraju(&graph);
        assert_eq!(components.len(), NODES);
        assert!(
            components
                .iter()
                .all(|component| *component == components[0]),
            "a closed chain is one component"
        );
    }

    #[test]
    fn generated_consumer_introspects_all_supported_type_categories() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar DateTime @specifiedBy(url: "https://example.com/date-time")
                enum Status { ACTIVE LEGACY @deprecated(reason: "Use ACTIVE") }
                input Filter {
                    limit: Int! = 10
                    status: Status = ACTIVE
                    enabled: Boolean = true
                    ratio: Float = 1.5
                    label: String = "visible"
                    at: DateTime
                    old: Int @deprecated(reason: "Use limit")
                }
                input Choice @oneOf { id: ID name: String }
                interface Node { id: ID! }
                type User implements Node { id: ID! }
                union Search = User
                directive @tag(label: String = "public") repeatable on FIELD_DEFINITION
                directive @old @deprecated(reason: "Use tag") on FIELD
                type Query {
                    lookup(filter: Filter, choice: Choice, limit: Int = 3,
                           old: Int @deprecated(reason: "Use limit")): [Search!]!
                        @deprecated(reason: "Use search")
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        assert_consumer(
            &format!("mod generated {{ {generated} }}"),
            include_str!("../tests/fixtures/introspection_consumer.rs"),
            true,
        );
    }

    #[test]
    fn generated_consumer_compiles_user_owned_custom_scalar_contracts() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar DateTime
                scalar Epoch

                type Query {
                    date(value: DateTime!): DateTime!
                    epoch(value: Epoch!): Epoch!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalars must be supported");
        assert_consumer(
            &format!("mod generated {{ {generated} }}"),
            r#"
                mod resolvers {
                    use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                    pub struct DateTime(String);

                    impl Scalar for DateTime {
                        fn parse_literal(_: &ScalarLiteral) -> Result<Self, ScalarError> {
                            Err(ScalarError::new("not executed"))
                        }

                        fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                            Err(ScalarError::new("not executed"))
                        }

                        fn serialize(&self) -> Result<JsonValue, ScalarError> {
                            Ok(self.0.as_str().into())
                        }
                    }

                    pub struct Epoch(i64);

                    impl Scalar for Epoch {
                        fn parse_literal(_: &ScalarLiteral) -> Result<Self, ScalarError> {
                            Err(ScalarError::new("not executed"))
                        }

                        fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                            Err(ScalarError::new("not executed"))
                        }

                        fn serialize(&self) -> Result<JsonValue, ScalarError> {
                            Ok(self.0.into())
                        }
                    }
                }

                struct Query;
                impl generated::resolvers::QueryResolver<()> for Query {}

                impl necrassrs::Resolver<generated::fields::Query::date, ()> for Query {
                    type Output = resolvers::DateTime;

                    async fn resolve(
                        &self,
                        _: &(),
                        args: generated::types::Query::date::Args,
                    ) -> Result<Self::Output, necrassrs::ResolverError> {
                        Ok(args.value)
                    }
                }

                impl necrassrs::Resolver<generated::fields::Query::epoch, ()> for Query {
                    type Output = resolvers::Epoch;

                    async fn resolve(
                        &self,
                        _: &(),
                        args: generated::types::Query::epoch::Args,
                    ) -> Result<Self::Output, necrassrs::ResolverError> {
                        Ok(args.value)
                    }
                }

                fn main() {
                    let _ = generated::SDL;
                    let _ = generated::dispatch::SchemaDispatcher::new(Query);
                }
            "#,
            true,
        );
    }

    #[test]
    fn generated_custom_scalar_result_uses_application_serialization() {
        let schema = Schema::parse_and_validate(
            "scalar DateTime type Query { now: DateTime! }",
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r#"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct DateTime(String);

                impl DateTime {
                    pub fn new(value: &str) -> Self {
                        Self(value.to_owned())
                    }
                }

                impl Scalar for DateTime {
                    fn parse_literal(_: &ScalarLiteral) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("not used"))
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("not used"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::now, ()> for Query {
                type Output = resolvers::DateTime;

                async fn resolve(
                    &self,
                    _: &(),
                    _: generated::types::Query::now::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(resolvers::DateTime::new("2026-10-22T00:00:00Z"))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let response = futures::executor::block_on(necrassrs::execute(
                    &schema,
                    &necrassrs::Request::new("{ now }"),
                    &dispatcher,
                    &(),
                ));

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({
                        "data": { "now": "2026-10-22T00:00:00Z" }
                    }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_result_errors_preserve_path_and_nullability() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar Epoch
                type Query {
                    epoch(value: Int!): Epoch!
                    optionalEpoch(value: Int!): Epoch
                    sibling: String!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r#"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct Epoch(i64);

                impl Epoch {
                    pub fn new(value: i32) -> Self {
                        Self(i64::from(value))
                    }
                }

                impl Scalar for Epoch {
                    fn parse_literal(_: &ScalarLiteral) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("not used"))
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("not used"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        if self.0 < 0 {
                            Err(ScalarError::new("negative epoch"))
                        } else {
                            Ok(self.0.into())
                        }
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::epoch, ()> for Query {
                type Output = resolvers::Epoch;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::epoch::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(resolvers::Epoch::new(args.value))
                }
            }

            impl necrassrs::Resolver<generated::fields::Query::optionalEpoch, ()> for Query {
                type Output = Option<resolvers::Epoch>;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::optionalEpoch::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(resolvers::Epoch::new(args.value)))
                }
            }

            impl necrassrs::Resolver<generated::fields::Query::sibling, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _: &(),
                    _: generated::types::Query::sibling::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok("ok".to_owned())
                }
            }

            fn execute(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
                document: &str,
            ) -> serde_json::Value {
                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &necrassrs::Request::new(document),
                    dispatcher,
                    &(),
                ))).unwrap()
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);

                assert_eq!(
                    execute(&schema, &dispatcher, "{ epoch(value: 7) }"),
                    serde_json::json!({ "data": { "epoch": 7 } }),
                );

                let nullable = execute(
                    &schema,
                    &dispatcher,
                    "{ optionalEpoch(value: -1) sibling }",
                );
                assert_eq!(
                    nullable["data"],
                    serde_json::json!({ "optionalEpoch": null, "sibling": "ok" }),
                );
                assert_eq!(nullable["errors"][0]["message"], "negative epoch");
                assert_eq!(
                    nullable["errors"][0]["path"],
                    serde_json::json!(["optionalEpoch"]),
                );

                let non_null = execute(
                    &schema,
                    &dispatcher,
                    "{ epoch(value: -1) sibling }",
                );
                assert!(non_null["data"].is_null());
                assert_eq!(non_null["errors"][0]["message"], "negative epoch");
                assert_eq!(
                    non_null["errors"][0]["path"],
                    serde_json::json!(["epoch"]),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_input_preserves_literal_kinds() {
        let schema = Schema::parse_and_validate(
            "scalar StringOnly type Query { echo(value: StringOnly!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r##"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct StringOnly(String);

                impl StringOnly {
                    pub fn into_inner(self) -> String {
                        self.0
                    }
                }

                impl Scalar for StringOnly {
                    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
                        match value {
                            ScalarLiteral::String(value) => Ok(Self(value.to_owned())),
                            _ => Err(ScalarError::new("expected a string literal")),
                        }
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("variable coercion is not expected"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::echo, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(args.value.into_inner())
                }
            }

            fn execute(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
                document: &str,
            ) -> serde_json::Value {
                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &necrassrs::Request::new(document),
                    dispatcher,
                    &(),
                ))).unwrap()
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);

                assert_eq!(
                    execute(&schema, &dispatcher, r#"{ echo(value: "literal") }"#),
                    serde_json::json!({ "data": { "echo": "literal" } }),
                );

                let rejected = execute(&schema, &dispatcher, "{ echo(value: ENUM_LITERAL) }");
                assert_eq!(rejected["data"], serde_json::Value::Null);
                assert_eq!(rejected["errors"][0]["message"], "expected a string literal");
                assert_eq!(
                    rejected["errors"][0]["path"],
                    serde_json::json!(["echo"]),
                );
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_input_preserves_nested_literal_kinds() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar StringOnly
                input Payload { value: StringOnly! }
                type Query {
                    echo(values: [StringOnly!]!, payload: Payload!): String!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r##"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct StringOnly(String);

                impl StringOnly {
                    pub fn into_inner(self) -> String {
                        self.0
                    }
                }

                impl Scalar for StringOnly {
                    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
                        match value {
                            ScalarLiteral::String(value) => Ok(Self(value.to_owned())),
                            _ => Err(ScalarError::new("expected a string literal")),
                        }
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("variable coercion is not expected"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::echo, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!(
                        "{},{}",
                        args.values.into_iter().next().unwrap().into_inner(),
                        args.payload.value.into_inner(),
                    ))
                }
            }

            fn execute(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
                document: &str,
            ) -> serde_json::Value {
                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &necrassrs::Request::new(document),
                    dispatcher,
                    &(),
                ))).unwrap()
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);

                assert_eq!(
                    execute(
                        &schema,
                        &dispatcher,
                        r#"{ echo(values: ["list"], payload: { value: "object" }) }"#,
                    ),
                    serde_json::json!({ "data": { "echo": "list,object" } }),
                );

                for document in [
                    r#"{ echo(values: [ENUM_LITERAL], payload: { value: "object" }) }"#,
                    r#"{ echo(values: ["list"], payload: { value: ENUM_LITERAL }) }"#,
                ] {
                    let rejected = execute(&schema, &dispatcher, document);
                    assert_eq!(rejected["data"], serde_json::Value::Null);
                    assert_eq!(
                        rejected["errors"][0]["message"],
                        "expected a string literal",
                    );
                    assert_eq!(
                        rejected["errors"][0]["path"],
                        serde_json::json!(["echo"]),
                    );
                }
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_input_defaults_preserve_literal_kinds() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar EnumOnly
                input Payload { value: EnumOnly! = DEFAULT_VALUE }
                type Query { echo(payload: Payload! = {}): String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r#"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct EnumOnly(String);

                impl EnumOnly {
                    pub fn into_inner(self) -> String {
                        self.0
                    }
                }

                impl Scalar for EnumOnly {
                    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
                        match value {
                            ScalarLiteral::Enum(value) => Ok(Self(value.as_str().to_owned())),
                            _ => Err(ScalarError::new("expected an enum literal")),
                        }
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("variable coercion is not expected"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::echo, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(args.payload.value.into_inner())
                }
            }

            fn execute(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
                document: &str,
            ) -> serde_json::Value {
                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &necrassrs::Request::new(document),
                    dispatcher,
                    &(),
                ))).unwrap()
            }

            fn execute_with_payload(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
            ) -> serde_json::Value {
                let variables = serde_json::from_value(serde_json::json!({
                    "payload": {},
                })).unwrap();
                let request = necrassrs::Request::new(
                    "query($payload: Payload!) { echo(payload: $payload) }",
                ).with_variables(variables);
                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &request,
                    dispatcher,
                    &(),
                ))).unwrap()
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);

                for document in [
                    "{ echo }",
                    "{ echo(payload: {}) }",
                    "query($payload: Payload! = {}) { echo(payload: $payload) }",
                ] {
                    assert_eq!(
                        execute(&schema, &dispatcher, document),
                        serde_json::json!({ "data": { "echo": "DEFAULT_VALUE" } }),
                        "{document}",
                    );
                }
                assert_eq!(
                    execute_with_payload(&schema, &dispatcher),
                    serde_json::json!({ "data": { "echo": "DEFAULT_VALUE" } }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_accepts_integer_literals_outside_json_range() {
        let schema = Schema::parse_and_validate(
            "scalar BigInt type Query { echo(value: BigInt!): String! }",
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r#"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct BigInt(String);

                impl BigInt {
                    pub fn into_inner(self) -> String { self.0 }
                }

                impl Scalar for BigInt {
                    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
                        match value {
                            ScalarLiteral::Int(value) => Ok(Self(value.as_str().to_owned())),
                            _ => Err(ScalarError::new("expected an integer literal")),
                        }
                    }

                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> {
                        Err(ScalarError::new("variable coercion is not expected"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::echo, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _: &(),
                    args: generated::types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(args.value.into_inner())
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let integer = "9".repeat(400);
                let request = necrassrs::Request::new(format!("{{ echo(value: {integer}) }}"));
                let response = futures::executor::block_on(necrassrs::execute(
                    &schema,
                    &request,
                    &dispatcher,
                    &(),
                ));
                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "echo": integer } }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_custom_scalar_variables_are_coerced_before_resolvers() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar StringOnly
                type Query {
                    ping: String!
                    echo(value: StringOnly!): String!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).expect("custom scalar contracts must generate");
        let consumer = r#"
            use std::sync::atomic::{AtomicUsize, Ordering};

            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};

                pub struct StringOnly(String);

                impl StringOnly {
                    pub fn into_inner(self) -> String {
                        self.0
                    }
                }

                impl Scalar for StringOnly {
                    fn parse_literal(value: &ScalarLiteral) -> Result<Self, ScalarError> {
                        match value {
                            ScalarLiteral::String(value) => Ok(Self(value.to_owned())),
                            _ => Err(ScalarError::new("expected a string literal")),
                        }
                    }

                    fn parse_value(value: &JsonValue) -> Result<Self, ScalarError> {
                        value
                            .as_str()
                            .map(|value| Self(value.to_owned()))
                            .ok_or_else(|| ScalarError::new("expected a string value"))
                    }

                    fn serialize(&self) -> Result<JsonValue, ScalarError> {
                        Ok(self.0.as_str().into())
                    }
                }
            }

            struct Query;
            impl generated::resolvers::QueryResolver<AtomicUsize> for Query {}

            impl necrassrs::Resolver<generated::fields::Query::ping, AtomicUsize> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    calls: &AtomicUsize,
                    _: generated::types::Query::ping::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok("pong".to_owned())
                }
            }

            impl necrassrs::Resolver<generated::fields::Query::echo, AtomicUsize> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    calls: &AtomicUsize,
                    args: generated::types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(args.value.into_inner())
                }
            }

            fn execute(
                schema: &necrassrs::Valid<necrassrs::Schema>,
                dispatcher: &generated::dispatch::SchemaDispatcher<Query>,
                calls: &AtomicUsize,
                value: serde_json::Value,
            ) -> serde_json::Value {
                let variables = serde_json::from_value(serde_json::json!({
                    "value": value,
                })).unwrap();
                let request = necrassrs::Request::new(
                    "query($value: StringOnly!) { ping echo(value: $value) }",
                ).with_variables(variables);

                serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    schema,
                    &request,
                    dispatcher,
                    calls,
                ))).unwrap()
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL,
                    "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let calls = AtomicUsize::new(0);

                assert_eq!(
                    execute(
                        &schema,
                        &dispatcher,
                        &calls,
                        serde_json::json!("variable"),
                    ),
                    serde_json::json!({
                        "data": { "ping": "pong", "echo": "variable" },
                    }),
                );
                assert_eq!(calls.swap(0, Ordering::Relaxed), 2);

                let rejected = execute(
                    &schema,
                    &dispatcher,
                    &calls,
                    serde_json::json!(3),
                );
                assert!(rejected.get("data").is_none());
                assert!(
                    rejected["errors"][0]["message"]
                        .as_str()
                        .unwrap()
                        .contains("expected a string value"),
                );
                assert!(rejected["errors"][0].get("path").is_none());
                assert_eq!(calls.load(Ordering::Relaxed), 0);
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn codegen_error_without_location_has_no_fabricated_source_or_span() {
        let schema = Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql")
            .expect("the test schema must be valid");
        let error = super::CodegenError::new("test error", &schema, None);

        assert_eq!(error.to_string(), "test error");
        assert!(error.source_code().is_none());
        assert_eq!(error.labels().into_iter().flatten().count(), 0);
    }

    #[test]
    fn generated_resolver_accepts_borrowed_context_and_returns_send_future() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! ping: String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use resolvers::QueryResolver;
            use necrassrs::Resolver;

            pub struct Query {
                greeting: String,
            }

            pub struct Context<'a> {
                suffix: &'a str,
            }

            impl<'ctx> QueryResolver<Context<'ctx>> for Query {}

            impl<'ctx> Resolver<fields::Query::hello, Context<'ctx>> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: types::Query::hello::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    std::future::ready(()).await;
                    Ok(format!("{} {}{}", self.greeting, args.name, context.suffix))
                }
            }

            impl<'ctx> Resolver<fields::Query::ping, Context<'ctx>> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _context: &Context<'ctx>,
                    _args: types::Query::ping::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    unimplemented!()
                }
            }

            pub fn check_contract<'a, C: Sync + 'a, R>(
                resolver: &'a R,
                context: &'a C,
                args: types::Query::hello::Args,
            ) -> impl Future<Output = Result<String, necrassrs::ResolverError>> + Send + 'a
            where
                R: QueryResolver<C>
                    + Resolver<fields::Query::hello, C, Output = String>
                    + 'a,
            {
                <R as Resolver<fields::Query::hello, C>>::resolve(resolver, context, args)
            }

            pub fn check() {
                let query = Query { greeting: String::from("Hello") };
                let suffix = String::from("!");
                let context = Context { suffix: &suffix };
                let args = types::Query::hello::Args { name: String::from("Sheri") };
                let future = check_contract(&query, &context, args);
                drop(future);
                let unimplemented = <Query as Resolver<
                    fields::Query::ping,
                    Context<'_>,
                >>::resolve(&query, &context, types::Query::ping::Args {});
                drop(unimplemented);
            }
        "#;

        assert_consumer_compiles(&generated, consumer);
    }

    #[test]
    fn generated_dispatch_executes_hello_with_embedded_sdl() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::Resolver;

            struct Query;
            struct Context<'a> { greeting: &'a str }

            impl<'ctx> QueryResolver<Context<'ctx>> for Query {}

            impl<'ctx> Resolver<fields::Query::hello, Context<'ctx>> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: types::Query::hello::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!("{}, {}", context.greeting, args.name))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let greeting = String::from("Hello");
                let context = Context { greeting: &greeting };
                let request = necrassrs::Request::new("{ hello(name: \"Sheri\") }");
                let future = necrassrs::execute(&schema, &request, &dispatcher, &context);
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "hello": "Hello, Sheri" } }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_dispatch_executes_query_and_mutation_roots() {
        let schema = Schema::parse_and_validate(
            r#"
                schema { query: ReadRoot mutation: WriteRoot }
                type ReadRoot { current: Counter! }
                type WriteRoot {
                    increment(by: Int!): Counter!
                    current: Counter!
                    fail: Counter!
                }
                type Counter { value(tag: Int = 0): Int! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("mutation generation must succeed");
        let consumer = r##"
            mod resolvers {
                pub struct Counter {
                    pub value: i32,
                    pub completion: &'static str,
                }
            }

            use generated::{fields, resolvers::{ReadRootResolver, WriteRootResolver}, types};
            use necrassrs::{Field, Request, Resolver, ResolverError};
            use resolvers::Counter;
            use std::sync::{
                Arc, Mutex,
                atomic::{AtomicI32, Ordering},
            };

            struct Query(Arc<AtomicI32>);
            struct Mutation(Arc<AtomicI32>);
            struct Context<'a> {
                events: &'a Mutex<Vec<&'static str>>,
            }

            impl<'ctx> ReadRootResolver<Context<'ctx>> for Query {}
            impl<'ctx> WriteRootResolver<Context<'ctx>> for Mutation {}

            impl<'ctx> Resolver<fields::ReadRoot::current, Context<'ctx>> for Query {
                type Output = Counter;

                async fn resolve(
                    &self,
                    _context: &Context<'ctx>,
                    _args: <fields::ReadRoot::current as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    Ok(Counter {
                        value: self.0.load(Ordering::Relaxed),
                        completion: "query-complete",
                    })
                }
            }

            impl<'ctx> Resolver<fields::WriteRoot::increment, Context<'ctx>> for Mutation {
                type Output = Counter;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: types::WriteRoot::increment::Args,
                ) -> Result<Self::Output, ResolverError> {
                    context.events.lock().unwrap().push("first-root");
                    Ok(Counter {
                        value: self.0.fetch_add(args.by, Ordering::Relaxed) + args.by,
                        completion: "first-complete",
                    })
                }
            }

            impl<'ctx> Resolver<fields::WriteRoot::current, Context<'ctx>> for Mutation {
                type Output = Counter;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    _args: <fields::WriteRoot::current as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    assert_eq!(
                        *context.events.lock().unwrap(),
                        ["first-root", "first-complete"],
                    );
                    context.events.lock().unwrap().push("second-root");
                    Ok(Counter {
                        value: self.0.load(Ordering::Relaxed),
                        completion: "second-complete",
                    })
                }
            }

            impl<'ctx> Resolver<fields::WriteRoot::fail, Context<'ctx>> for Mutation {
                type Output = Counter;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    _args: <fields::WriteRoot::fail as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    context.events.lock().unwrap().push("failed-root");
                    Err(ResolverError::new("Mutation failed.")
                        .with_extension("code", "MUTATION_FAILED"))
                }
            }

            impl<'ctx> Resolver<fields::Counter::value, Context<'ctx>> for Counter {
                type Output = i32;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    _args: <fields::Counter::value as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    context.events.lock().unwrap().push(self.completion);
                    Ok(self.value)
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let value = Arc::new(AtomicI32::new(0));
                let dispatcher = generated::dispatch::SchemaDispatcher::new(
                    Query(Arc::clone(&value)),
                    Mutation(Arc::clone(&value)),
                );
                let events = Mutex::new(Vec::new());
                let context = Context { events: &events };

                let query = Request::new("query { current { value } }");
                let response = futures::executor::block_on(necrassrs::execute(
                    &schema, &query, &dispatcher, &context,
                ));
                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "current": { "value": 0 } } }),
                );
                events.lock().unwrap().clear();

                let mutation = Request::new(r#"
                    mutation Update($include: Boolean!) {
                        first: increment(by: 1) { value ...CounterFields }
                        first: increment(by: 1) { value }
                        ...More
                    }
                    fragment More on WriteRoot {
                        ignored: increment(by: 100) @skip(if: true) { value }
                        second: current @include(if: $include) { value ...CounterFields }
                    }
                    fragment CounterFields on Counter { value }
                "#).with_variables(
                    serde_json::from_value(serde_json::json!({ "include": true })).unwrap(),
                );
                let future = necrassrs::execute(&schema, &mutation, &dispatcher, &context);
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);
                assert_eq!(
                    serde_json::to_string(&response).unwrap(),
                    r#"{"data":{"first":{"value":1},"second":{"value":1}}}"#,
                );
                assert_eq!(
                    *events.lock().unwrap(),
                    ["first-root", "first-complete", "second-root", "second-complete"],
                );

                events.lock().unwrap().clear();
                let failed = Request::new(
                    "mutation { failed: fail { value } after: current { value } }",
                );
                let response = serde_json::to_value(futures::executor::block_on(
                    necrassrs::execute(&schema, &failed, &dispatcher, &context),
                )).unwrap();
                assert_eq!(response["data"], serde_json::Value::Null);
                assert_eq!(response["errors"][0]["message"], "Mutation failed.");
                assert_eq!(response["errors"][0]["path"], serde_json::json!(["failed"]));
                assert_eq!(response["errors"][0]["extensions"]["code"], "MUTATION_FAILED");
                assert_eq!(*events.lock().unwrap(), ["failed-root"]);

                let recovery = Request::new("query { current { value } }");
                let response = futures::executor::block_on(necrassrs::execute(
                    &schema, &recovery, &dispatcher, &context,
                ));
                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "current": { "value": 1 } } }),
                );
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_mutation_dispatch_includes_mutation_only_objects() {
        let schema = Schema::parse_and_validate(
            r#"
                schema { query: ReadRoot mutation: WriteRoot }
                type ReadRoot { version: String! }
                type WriteRoot { create: Receipt! }
                type Receipt { label: String! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("mutation generation must succeed");
        let consumer = r#"
            mod resolvers {
                pub struct Receipt {
                    pub label: String,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};

            struct Query;
            struct Mutation;

            impl generated::resolvers::ReadRootResolver<()> for Query {}
            impl generated::resolvers::WriteRootResolver<()> for Mutation {}

            impl Resolver<fields::ReadRoot::version, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _context: &(),
                    _args: <fields::ReadRoot::version as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    unimplemented!()
                }
            }

            impl Resolver<fields::WriteRoot::create, ()> for Mutation {
                type Output = resolvers::Receipt;

                async fn resolve(
                    &self,
                    _context: &(),
                    _args: <fields::WriteRoot::create as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    unimplemented!()
                }
            }

            pub fn check() {
                fn require_dispatcher<D: necrassrs::Dispatcher<()>>(_: D) {}
                let _ = generated::SDL;
                require_dispatcher(generated::dispatch::SchemaDispatcher::new(Query, Mutation));
            }
        "#;

        assert_consumer_compiles(&format!("mod generated {{ {generated} }}"), consumer);
    }

    #[test]
    fn generated_query_leaf_dispatch_uses_field_resolver() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::Resolver;

            struct Query;
            struct Context<'a> { greeting: &'a str }

            impl<'ctx> QueryResolver<Context<'ctx>> for Query {}

            impl<'ctx> Resolver<fields::Query::hello, Context<'ctx>> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: types::Query::hello::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!("{}, {}", context.greeting, args.name))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let greeting = String::from("Hello");
                let context = Context { greeting: &greeting };
                let request = necrassrs::Request::new("{ hello(name: \"Sheri\") }");
                let response = futures::executor::block_on(
                    necrassrs::execute(&schema, &request, &dispatcher, &context),
                );

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "hello": "Hello, Sheri" } }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_a_nested_field_against_its_parent_object() {
        let schema = Schema::parse_and_validate(
            "type Query { viewer: User! } type User { name: String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("composite generation must succeed");
        let consumer = r#"
            mod resolvers {
                pub struct User {
                    pub name: String,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};

            struct Query;

            impl<C> generated::resolvers::QueryResolver<C> for Query {}

            impl<C: Sync> Resolver<fields::Query::viewer, C> for Query {
                type Output = resolvers::User;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::viewer as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(resolvers::User { name: String::from("Sheri") })
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let request = necrassrs::Request::new("{ viewer { name } }");
                let future = necrassrs::execute(&schema, &request, &dispatcher, &());
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({ "data": { "viewer": { "name": "Sheri" } } }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_object_list_items_against_each_parent() {
        let schema = Schema::parse_and_validate(
            "type Query { users: [User!]! } type User { greeting(prefix: String!): String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("Object list generation must succeed");
        let consumer = r#"
            mod resolvers {
                pub struct User {
                    pub name: String,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};
            use resolvers::User;

            struct Query;
            struct Context<'a> { punctuation: &'a str }

            impl<C> generated::resolvers::QueryResolver<C> for Query {}

            impl<C: Sync> Resolver<fields::Query::users, C> for Query {
                type Output = Vec<User>;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::users as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(vec![
                        User { name: String::from("Sheri") },
                        User { name: String::from("Riri") },
                    ])
                }
            }

            impl<'ctx> Resolver<fields::User::greeting, Context<'ctx>> for User {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: <fields::User::greeting as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!("{}, {}{}", args.prefix, self.name, context.punctuation))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let punctuation = String::from("!");
                let context = Context { punctuation: &punctuation };
                let request = necrassrs::Request::new(
                    "{ users { greeting(prefix: \"Hello\") } }",
                );
                let future = necrassrs::execute(&schema, &request, &dispatcher, &context);
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({
                        "data": {
                            "users": [
                                { "greeting": "Hello, Sheri!" },
                                { "greeting": "Hello, Riri!" },
                            ],
                        },
                    }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_preserves_nullable_object_containers_and_items() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query {
                    present: User
                    missing: User
                    users: [User]
                    missingUsers: [User]
                }
                type User { name: String! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("nullable Object generation must succeed");
        let consumer = r#"
            mod resolvers {
                pub struct User {
                    pub name: String,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};
            use resolvers::User;

            struct Query;

            impl<C> generated::resolvers::QueryResolver<C> for Query {}

            impl<C: Sync> Resolver<fields::Query::present, C> for Query {
                type Output = Option<User>;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::present as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(User { name: String::from("Sheri") }))
                }
            }

            impl<C: Sync> Resolver<fields::Query::missing, C> for Query {
                type Output = Option<User>;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::missing as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(None)
                }
            }

            impl<C: Sync> Resolver<fields::Query::users, C> for Query {
                type Output = Option<Vec<Option<User>>>;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::users as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(vec![
                        Some(User { name: String::from("Sheri") }),
                        None,
                        Some(User { name: String::from("Riri") }),
                    ]))
                }
            }

            impl<C: Sync> Resolver<fields::Query::missingUsers, C> for Query {
                type Output = Option<Vec<Option<User>>>;

                async fn resolve(
                    &self,
                    _context: &C,
                    _args: <fields::Query::missingUsers as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(None)
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let request = necrassrs::Request::new(
                    "{ present { name } missing { name } users { name } missingUsers { name } }",
                );
                let future = necrassrs::execute(
                    &schema,
                    &request,
                    &dispatcher,
                    &(),
                );
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({
                        "data": {
                            "present": { "name": "Sheri" },
                            "missing": null,
                            "users": [
                                { "name": "Sheri" },
                                null,
                                { "name": "Riri" },
                            ],
                            "missingUsers": null,
                        },
                    }),
                );
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_composite_errors_follow_nullability_and_recover() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query {
                    sibling: String!
                    object: User
                    items: [User]
                    list: [User!]
                    abstract: Search
                    strict(fail: Boolean!): User!
                }
                union Search = User | Organization
                type User { value(tag: Int = 0): String! }
                type Organization { value: String! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("composite generation must succeed");
        let consumer = r##"
            mod resolvers {
                pub struct User { pub value: &'static str, pub fail: bool }
                pub struct Organization { pub value: String }
            }

            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::{Field, Resolver};
            use resolvers::User;
            use std::sync::atomic::{AtomicUsize, Ordering};

            struct Query;
            struct Context { calls: AtomicUsize }

            impl QueryResolver<Context> for Query {}

            impl Resolver<fields::Query::sibling, Context> for Query {
                type Output = String;

                async fn resolve(
                    &self,
                    _context: &Context,
                    _args: types::Query::sibling::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(String::from("safe"))
                }
            }

            impl Resolver<fields::Query::object, Context> for Query {
                type Output = Option<User>;

                async fn resolve(
                    &self,
                    _context: &Context,
                    _args: <fields::Query::object as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(User { value: "object", fail: true }))
                }
            }

            impl Resolver<fields::Query::items, Context> for Query {
                type Output = Option<Vec<Option<User>>>;

                async fn resolve(
                    &self,
                    _context: &Context,
                    _args: <fields::Query::items as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(vec![
                        Some(User { value: "first", fail: false }),
                        Some(User { value: "second", fail: true }),
                        Some(User { value: "third", fail: false }),
                    ]))
                }
            }

            impl Resolver<fields::Query::list, Context> for Query {
                type Output = Option<Vec<User>>;

                async fn resolve(
                    &self,
                    _context: &Context,
                    _args: <fields::Query::list as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(vec![
                        User { value: "first", fail: false },
                        User { value: "second", fail: true },
                        User { value: "third", fail: false },
                    ]))
                }
            }

            impl Resolver<fields::Query::r#abstract, Context> for Query {
                type Output = Option<types::Search>;

                async fn resolve(
                    &self,
                    _context: &Context,
                    _args: <fields::Query::r#abstract as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(types::Search::User(User { value: "abstract", fail: true })))
                }
            }

            impl Resolver<fields::Query::strict, Context> for Query {
                type Output = User;

                async fn resolve(
                    &self,
                    _context: &Context,
                    args: <fields::Query::strict as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    if args.fail {
                        Err(necrassrs::ResolverError::new("value failed")
                            .with_extension("code", "VALUE_FAILED"))
                    } else {
                        Ok(User { value: "recovered", fail: false })
                    }
                }
            }

            impl Resolver<fields::User::value, Context> for User {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context,
                    _args: <fields::User::value as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    context.calls.fetch_add(1, Ordering::Relaxed);
                    if self.fail {
                        Err(necrassrs::ResolverError::new("value failed")
                            .with_extension("code", "VALUE_FAILED"))
                    } else {
                        Ok(String::from(self.value))
                    }
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let context = Context { calls: AtomicUsize::new(0) };
                let run = |document| {
                    let request = necrassrs::Request::new(document);
                    serde_json::to_value(futures::executor::block_on(
                        necrassrs::execute(&schema, &request, &dispatcher, &context),
                    )).unwrap()
                };
                let assert_failure = |response: &serde_json::Value,
                                      data: serde_json::Value,
                                      path: serde_json::Value| {
                    assert_eq!(response["data"], data);
                    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                    assert_eq!(response["errors"][0]["message"], "value failed");
                    assert_eq!(response["errors"][0]["extensions"]["code"], "VALUE_FAILED");
                    assert_eq!(response["errors"][0]["path"], path);
                };

                let object = run("{ sibling nested: object { broken: value } }");
                assert_failure(
                    &object,
                    serde_json::json!({ "sibling": "safe", "nested": null }),
                    serde_json::json!(["nested", "broken"]),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 1);

                let items = run("{ sibling nullableItems: items { value } }");
                assert_failure(
                    &items,
                    serde_json::json!({
                        "sibling": "safe",
                        "nullableItems": [
                            { "value": "first" },
                            null,
                            { "value": "third" },
                        ],
                    }),
                    serde_json::json!(["nullableItems", 1, "value"]),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 4);

                let list = run("{ sibling nullableList: list { value } }");
                assert_failure(
                    &list,
                    serde_json::json!({ "sibling": "safe", "nullableList": null }),
                    serde_json::json!(["nullableList", 1, "value"]),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 7);

                let abstract_value = run(
                    "{ sibling result: abstract { ... on User { broken: value } } }",
                );
                assert_failure(
                    &abstract_value,
                    serde_json::json!({ "sibling": "safe", "result": null }),
                    serde_json::json!(["result", "broken"]),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 8);

                let strict = run("{ sibling root: strict(fail: true) { value } }");
                assert_failure(
                    &strict,
                    serde_json::Value::Null,
                    serde_json::json!(["root"]),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 8);

                assert_eq!(
                    run("{ root: strict(fail: false) { value } }") ,
                    serde_json::json!({
                        "data": { "root": { "value": "recovered" } },
                    }),
                );
                assert_eq!(context.calls.load(Ordering::Relaxed), 9);
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_multilevel_objects_once_against_each_parent() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query { viewer: User! }
                type User { organization(code: String!): Organization! }
                type Organization {
                    label(prefix: String!): String!
                    secret: String!
                }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated =
            super::generate(&schema).expect("multilevel Object generation must succeed");
        let consumer = r##"
            mod resolvers {
                use std::sync::{Arc, atomic::AtomicUsize};
                pub struct User {
                    pub organization_name: String,
                    pub calls: Arc<AtomicUsize>,
                }
                pub struct Organization {
                    pub name: String,
                    pub calls: Arc<AtomicUsize>,
                    pub secret: necrassrs::Stored<String>,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};
            use resolvers::{Organization, User};
            use std::sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            };

            struct Query { calls: Arc<AtomicUsize> }
            struct Context<'a> { punctuation: &'a str }

            impl<C> generated::resolvers::QueryResolver<C> for Query {}

            impl<'ctx> Resolver<fields::Query::viewer, Context<'ctx>> for Query {
                type Output = User;

                async fn resolve(
                    &self,
                    _context: &Context<'ctx>,
                    _args: <fields::Query::viewer as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(User {
                        organization_name: String::from("Sheri Labs"),
                        calls: Arc::clone(&self.calls),
                    })
                }
            }

            impl<'ctx> Resolver<fields::User::organization, Context<'ctx>> for User {
                type Output = Organization;

                async fn resolve(
                    &self,
                    _context: &Context<'ctx>,
                    args: <fields::User::organization as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Organization {
                        name: format!("{}-{}", self.organization_name, args.code),
                        calls: Arc::clone(&self.calls),
                        secret: necrassrs::Stored::Unselected,
                    })
                }
            }

            impl<'ctx> Resolver<fields::Organization::label, Context<'ctx>> for Organization {
                type Output = String;

                async fn resolve(
                    &self,
                    context: &Context<'ctx>,
                    args: <fields::Organization::label as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    self.calls.fetch_add(1, Ordering::Relaxed);
                    Ok(format!("{}: {}{}", args.prefix, self.name, context.punctuation))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let calls = Arc::new(AtomicUsize::new(0));
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query {
                    calls: Arc::clone(&calls),
                });
                let punctuation = String::from("!");
                let context = Context { punctuation: &punctuation };
                let request = necrassrs::Request::new(r#"
                    query {
                        viewer {
                            company: organization(code: "42") {
                                display: label(prefix: "Org")
                                ...OrganizationLabel
                            }
                        }
                    }
                    fragment OrganizationLabel on Organization {
                        display: label(prefix: "Org")
                    }
                "#);
                let future = necrassrs::execute(&schema, &request, &dispatcher, &context);
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(calls.load(Ordering::Relaxed), 1);
                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({
                        "data": {
                            "viewer": {
                                "company": {
                                    "display": "Org: Sheri Labs-42!",
                                },
                            },
                        },
                    }),
                );
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_recursive_objects_to_a_finite_depth() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query { viewer: User! }
                type User {
                    name: String!
                    friend: User
                }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("recursive Object generation must succeed");
        let consumer = r##"
            mod resolvers {
                pub struct User {
                    pub remaining: u8,
                    pub name: String,
                }
            }

            use generated::fields;
            use necrassrs::{Field, Resolver};
            use resolvers::User;

            struct Query;

            impl generated::resolvers::QueryResolver<()> for Query {}

            impl Resolver<fields::Query::viewer, ()> for Query {
                type Output = User;

                async fn resolve(
                    &self,
                    _context: &(),
                    _args: <fields::Query::viewer as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(User { remaining: 2, name: String::from("User 2") })
                }
            }

            impl Resolver<fields::User::friend, ()> for User {
                type Output = Option<User>;

                async fn resolve(
                    &self,
                    _context: &(),
                    _args: <fields::User::friend as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(self.remaining.checked_sub(1).map(|remaining| User {
                        remaining,
                        name: format!("User {remaining}"),
                    }))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let request = necrassrs::Request::new(r#"
                    query {
                        viewer {
                            name
                            friend {
                                name
                                friend {
                                    name
                                    friend { name }
                                }
                            }
                        }
                    }
                "#);
                let future = necrassrs::execute(&schema, &request, &dispatcher, &());
                fn assert_send<T: Send>(_: &T) {}
                assert_send(&future);
                let response = futures::executor::block_on(future);

                assert_eq!(
                    serde_json::to_value(response).unwrap(),
                    serde_json::json!({
                        "data": {
                            "viewer": {
                                "name": "User 2",
                                "friend": {
                                    "name": "User 1",
                                    "friend": {
                                        "name": "User 0",
                                        "friend": null,
                                    },
                                },
                            },
                        },
                    }),
                );
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_union_members_by_runtime_object_type() {
        let schema = Schema::parse_and_validate(
            r#"
                union SearchResult = User | Organization
                type Query { search(kind: String!): SearchResult! }
                type User { name: String! }
                type Organization { title: String! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("Union generation must succeed");
        let consumer = r##"
            mod resolvers {
                pub struct User { pub name: String }
                pub struct Organization { pub title: String }
            }

            use generated::{fields, types};
            use necrassrs::{Field, Resolver};
            use resolvers::{Organization, User};

            struct Query;

            impl generated::resolvers::QueryResolver<()> for Query {}

            impl Resolver<fields::Query::search, ()> for Query {
                type Output = types::SearchResult;

                async fn resolve(
                    &self,
                    _context: &(),
                    args: <fields::Query::search as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(match args.kind.as_str() {
                        "user" => types::SearchResult::User(User { name: String::from("Sheri") }),
                        "organization" => types::SearchResult::Organization(Organization {
                            title: String::from("Witch Court"),
                        }),
                        _ => return Err(necrassrs::ResolverError::new("unknown kind")),
                    })
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let document = r#"
                    query Search($kind: String!) {
                        search(kind: $kind) {
                            __typename
                            ... on User { label: name }
                            ... on Organization { label: title }
                        }
                    }
                "#;

                for (kind, type_name, label) in [
                    ("user", "User", "Sheri"),
                    ("organization", "Organization", "Witch Court"),
                ] {
                    let request = necrassrs::Request::new(document).with_variables(
                        serde_json::from_value(serde_json::json!({ "kind": kind })).unwrap(),
                    );
                    let future = necrassrs::execute(&schema, &request, &dispatcher, &());
                    fn assert_send<T: Send>(_: &T) {}
                    assert_send(&future);
                    let response = futures::executor::block_on(future);

                    assert_eq!(
                        serde_json::to_value(response).unwrap(),
                        serde_json::json!({
                            "data": {
                                "search": {
                                    "__typename": type_name,
                                    "label": label,
                                },
                            },
                        }),
                    );
                }
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_resolves_interface_implementers_and_inherited_fragments() {
        let schema = Schema::parse_and_validate(
            r#"
                interface Node { id: ID! }
                interface Named implements Node {
                    id: ID!
                    name: String!
                }
                type User implements Node & Named {
                    id: ID!
                    name: String!
                }
                type Organization implements Node & Named {
                    id: ID!
                    name: String!
                }
                type Query { entity(kind: String!): Node! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("Interface generation must succeed");
        let consumer = r##"
            mod resolvers {
                pub struct User { pub id: necrassrs::Id, pub name: String }
                pub struct Organization { pub id: necrassrs::Id, pub name: String }
            }

            use generated::{fields, types};
            use necrassrs::{Field, Resolver};
            use resolvers::{Organization, User};

            struct Query;

            impl generated::resolvers::QueryResolver<()> for Query {}

            impl Resolver<fields::Query::entity, ()> for Query {
                type Output = types::Node;

                async fn resolve(
                    &self,
                    _context: &(),
                    args: <fields::Query::entity as Field>::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(match args.kind.as_str() {
                        "user" => types::Node::User(User {
                            id: necrassrs::Id::from("user-1"),
                            name: String::from("Sheri"),
                        }),
                        "organization" => types::Node::Organization(Organization {
                            id: necrassrs::Id::from("organization-1"),
                            name: String::from("Witch Court"),
                        }),
                        _ => return Err(necrassrs::ResolverError::new("unknown kind")),
                    })
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let document = r#"
                    query Entity($kind: String!) {
                        entity(kind: $kind) {
                            __typename
                            id
                            ... on Named { name }
                        }
                    }
                "#;

                for (kind, type_name, id, name) in [
                    ("user", "User", "user-1", "Sheri"),
                    (
                        "organization",
                        "Organization",
                        "organization-1",
                        "Witch Court",
                    ),
                ] {
                    let request = necrassrs::Request::new(document).with_variables(
                        serde_json::from_value(serde_json::json!({ "kind": kind })).unwrap(),
                    );
                    let response = futures::executor::block_on(necrassrs::execute(
                        &schema,
                        &request,
                        &dispatcher,
                        &(),
                    ));

                    assert_eq!(
                        serde_json::to_value(response).unwrap(),
                        serde_json::json!({
                            "data": {
                                "entity": {
                                    "__typename": type_name,
                                    "id": id,
                                    "name": name,
                                },
                            },
                        }),
                    );
                }
            }
        "##;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_abstract_results_exclude_non_member_object_variants() {
        for (sdl, abstract_type) in [
            (
                "union Search = User | Organization \
                 type Query { search: Search } \
                 type User { id: ID! } \
                 type Organization { id: ID! } \
                 type Post { id: ID! }",
                "Search",
            ),
            (
                "interface Node { id: ID! } \
                 type Query { node: Node } \
                 type User implements Node { id: ID! } \
                 type Organization implements Node { id: ID! } \
                 type Post { id: ID! }",
                "Node",
            ),
        ] {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql")
                .expect("the test schema must be valid");
            let generated = super::generate(&schema).expect("abstract generation must succeed");
            let consumer = format!(
                r#"
                    mod resolvers {{
                        pub struct User {{ pub id: necrassrs::Id }}
                        pub struct Organization {{ pub id: necrassrs::Id }}
                        pub struct Post {{ pub id: necrassrs::Id }}
                    }}

                    fn invalid() {{
                        let _ = generated::types::{abstract_type}::Post(resolvers::Post {{
                            id: necrassrs::Id::from("1"),
                        }});
                    }}
                "#,
            );

            assert_consumer_fails(
                &format!("mod generated {{ {generated} }}"),
                &consumer,
                "E0599",
            );
        }
    }

    #[test]
    fn one_of_members_cannot_shadow_input_conversion() {
        let schema = Schema::parse_and_validate(
            "input Choice @oneOf { from_graphql_value: String _from_graphql_value: String } type Query { echo(value: Choice!): String! }",
            "schema.graphql",
        ).unwrap();
        let generated = super::generate(&schema).unwrap();
        assert_consumer(
            &generated,
            r#"
                struct Query;
                impl resolvers::QueryResolver<()> for Query {}
                impl necrassrs::Resolver<fields::Query::echo, ()> for Query {
                    type Output = String;
                    async fn resolve(&self, _: &(), args: types::Query::echo::Args)
                        -> Result<Self::Output, necrassrs::ResolverError> {
                        Ok(match args.value {
                            types::Choice::from_graphql_value(value)
                            | types::Choice::__from_graphql_value(value) => value,
                        })
                    }
                }
                fn main() {
                    let schema = necrassrs::Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
                    let dispatcher = dispatch::SchemaDispatcher::new(Query);
                    for name in ["from_graphql_value", "_from_graphql_value"] {
                        let request = necrassrs::Request::new(format!(
                            "{{ echo(value: {{{name}: \"Sheri\"}}) }}",
                        ));
                        let response = futures::executor::block_on(necrassrs::execute(
                            &schema, &request, &dispatcher, &(),
                        ));
                        assert_eq!(serde_json::to_value(response).unwrap(),
                            serde_json::json!({"data": {"echo": "Sheri"}}));
                    }
                }
            "#,
            true,
        );
    }

    #[test]
    fn scalar_primitives_cannot_be_shadowed_by_sdl_type_names() {
        let schema = Schema::parse_and_validate(
            r#"
                input i32 { name: String }
                input f64 { name: String }
                enum bool { YES NO }
                input Filter { number: Int! decimal: Float! flag: Boolean! }
                input Choice @oneOf { number: Int decimal: Float flag: Boolean }
                type Query { inspect(value: Filter!, choice: Choice!, shadow: i32, floating: f64, kind: bool): [String!]! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        assert_consumer(
            &format!("#[allow(non_camel_case_types)] pub mod generated {{ {generated} }}"),
            r#"
                use generated::{fields, types, resolvers::QueryResolver};
                struct Query;
                impl QueryResolver<()> for Query {}
                impl necrassrs::Resolver<fields::Query::inspect, ()> for Query {
                    type Output = Vec<String>;
                    async fn resolve(&self, _: &(), args: types::Query::inspect::Args)
                        -> Result<Self::Output, necrassrs::ResolverError> {
                        let number: ::core::primitive::i32 = args.value.number;
                        let decimal: ::core::primitive::f64 = args.value.decimal;
                        let flag: ::core::primitive::bool = args.value.flag;
                        let choice = match args.choice {
                            types::Choice::number(value) => value.to_string(),
                            types::Choice::decimal(value) => value.to_string(),
                            types::Choice::flag(value) => value.to_string(),
                        };
                        Ok(vec![number.to_string(), decimal.to_string(), flag.to_string(), choice])
                    }
                }
                fn main() {
                    let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                    let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                    for (member, expected) in [("number: 7", "7"), ("decimal: 1.5", "1.5"), ("flag: true", "true")] {
                        let request = necrassrs::Request::new(format!(
                            "{{ inspect(value: {{number: 2, decimal: 2.5, flag: false}}, choice: {{{member}}}) }}",
                        ));
                        let response = futures::executor::block_on(necrassrs::execute(
                            &schema, &request, &dispatcher, &(),
                        ));
                        assert_eq!(serde_json::to_value(response).unwrap(),
                            serde_json::json!({"data": {"inspect": ["2", "2.5", "false", expected]}}));
                    }
                }
            "#,
            true,
        );
    }

    #[test]
    fn generated_id_inputs_preserve_unbounded_integer_literals_and_defaults() {
        let schema = Schema::parse_and_validate(
            r#"
                input Holder {
                    id: ID! = 18446744073709551617
                    ids: [ID!]! = -18446744073709551617
                }
                type Query {
                    echo(value: ID! = 18446744073709551617): ID!
                    inspect(value: Holder! = {}): [ID!]!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        assert_consumer(
            &generated,
            r#"
                struct Query;
                impl resolvers::QueryResolver<()> for Query {}
                impl necrassrs::Resolver<fields::Query::echo, ()> for Query {
                    type Output = necrassrs::Id;
                    async fn resolve(&self, _: &(), args: types::Query::echo::Args)
                        -> Result<Self::Output, necrassrs::ResolverError> { Ok(args.value) }
                }
                impl necrassrs::Resolver<fields::Query::inspect, ()> for Query {
                    type Output = Vec<necrassrs::Id>;
                    async fn resolve(&self, _: &(), args: types::Query::inspect::Args)
                        -> Result<Self::Output, necrassrs::ResolverError> {
                        let mut ids = vec![args.value.id];
                        ids.extend(args.value.ids);
                        Ok(ids)
                    }
                }
                fn main() {
                    let schema = necrassrs::Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
                    let dispatcher = dispatch::SchemaDispatcher::new(Query);
                    let run = |document: &str, variables: serde_json::Value| {
                        let request = necrassrs::Request::new(document)
                            .with_variables(serde_json::from_value(variables).unwrap());
                        serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                            &schema, &request, &dispatcher, &(),
                        ))).unwrap()
                    };
                    for id in ["18446744073709551617".to_owned(), "-18446744073709551617".to_owned(), "9".repeat(400)] {
                        for document in [
                            format!("{{ echo(value: {id}) }}"),
                            format!("query($id: ID! = {id}) {{ echo(value: $id) }}"),
                        ] {
                            assert_eq!(run(&document, serde_json::json!({})),
                                serde_json::json!({"data": {"echo": id}}), "{document}");
                        }
                        let document = format!("{{ inspect(value: {{id: {id}, ids: {id}}}) }}");
                        assert_eq!(run(&document, serde_json::json!({})),
                            serde_json::json!({"data": {"inspect": [id, id]}}));
                        let document = format!("query($v: Holder! = {{id: {id}, ids: [{id}]}}) {{inspect(value: $v)}}");
                        assert_eq!(run(&document, serde_json::json!({})),
                            serde_json::json!({"data": {"inspect": [id, id]}}));
                    }
                    for (document, variables) in [
                        ("{ inspect }", serde_json::json!({})),
                        ("{ inspect(value: {}) }", serde_json::json!({})),
                        ("query($v: Holder! = {}) {inspect(value: $v)}", serde_json::json!({})),
                        ("query($v: Holder!) {inspect(value: $v)}", serde_json::json!({"v": {}})),
                    ] {
                        assert_eq!(run(document, variables), serde_json::json!({"data": {
                            "inspect": ["18446744073709551617", "-18446744073709551617"]
                        }}), "{document}");
                    }
                    assert_eq!(run("{ echo }", serde_json::json!({})),
                        serde_json::json!({"data": {"echo": "18446744073709551617"}}));
                }
            "#,
            true,
        );
    }

    #[test]
    fn generated_sdl_names_compile_with_naming_warnings_denied() {
        let schema = Schema::parse_and_validate(
            r#"
                enum status { open in_progress type self _self }
                input filter { status: status! next: filter }
                input choice @oneOf { filter: filter status: status }
                type Query { echo(value: filter!, choice: choice!): status! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        assert_consumer(
            &generated,
            r#"
                struct Query;
                impl resolvers::QueryResolver<()> for Query {}
                impl necrassrs::Resolver<fields::Query::echo, ()> for Query {
                    type Output = types::status;
                    async fn resolve(&self, _: &(), args: types::Query::echo::Args)
                        -> Result<Self::Output, necrassrs::ResolverError> {
                        Ok(match args.choice {
                            types::choice::filter(value) => value.status,
                            types::choice::status(value) => value,
                        })
                    }
                }
                fn main() {
                    let _: types::status = types::status::r#type;
                    let _: types::status = types::status::_self;
                    let _: types::status = types::status::__self;
                    let _: necrassrs::GraphQLInput<Box<types::filter>> =
                        types::filter { status: types::status::open, next: necrassrs::GraphQLInput::Undefined }.next;
                    let schema = necrassrs::Schema::parse_and_validate(SDL, "schema.graphql").unwrap();
                    let dispatcher = dispatch::SchemaDispatcher::new(Query);
                    for name in ["open", "in_progress", "type", "self", "_self"] {
                        let request = necrassrs::Request::new(format!(
                            "{{ echo(value: {{status: open}}, choice: {{status: {name}}}) }}",
                        ));
                        let response = futures::executor::block_on(necrassrs::execute(
                            &schema, &request, &dispatcher, &(),
                        ));
                        assert_eq!(serde_json::to_value(response).unwrap(),
                            serde_json::json!({"data": {"echo": name}}));
                    }
                }
            "#,
            true,
        );
    }

    #[test]
    fn generated_consumer_executes_leaf_boundaries_and_variable_numbers() {
        let schema = Schema::parse_and_validate(
            "type Query { integer(value: Int!): Int! float(value: Float!): Float! text(value: String!): String! boolean(value: Boolean!): Boolean! id(value: ID!): ID! nullable(value: [Int]): [Int] required(value: [Int]!): [Int]! nitems(value: [Int!]): [Int!] strict(value: [Int!]!): [Int!]! }",
            "schema.graphql",
        ).unwrap();
        let generated = super::generate(&schema).unwrap();
        let consumer = r##"
            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::Resolver;
            struct Query;
            impl QueryResolver<()> for Query {}
            macro_rules! echo {
                ($method:ident, $ty:ty) => {
                    impl Resolver<fields::Query::$method, ()> for Query {
                        type Output = $ty;
                        async fn resolve(&self, _: &(), args: types::Query::$method::Args)
                            -> Result<Self::Output, necrassrs::ResolverError> { Ok(args.value) }
                    }
                };
            }
            echo!(integer, i32);
            echo!(float, f64);
            echo!(text, String);
            echo!(boolean, bool);
            echo!(id, necrassrs::Id);
            echo!(required, Vec<Option<i32>>);
            echo!(strict, Vec<i32>);
            impl Resolver<fields::Query::nullable, ()> for Query {
                type Output = Option<Vec<Option<i32>>>;
                async fn resolve(&self, _: &(), args: types::Query::nullable::Args)
                    -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(match args.value {
                        necrassrs::GraphQLInput::Value(value) => Some(value),
                        necrassrs::GraphQLInput::Undefined | necrassrs::GraphQLInput::Null => None,
                    })
                }
            }
            impl Resolver<fields::Query::nitems, ()> for Query {
                type Output = Option<Vec<i32>>;
                async fn resolve(&self, _: &(), args: types::Query::nitems::Args)
                    -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(match args.value {
                        necrassrs::GraphQLInput::Value(value) => Some(value),
                        necrassrs::GraphQLInput::Undefined | necrassrs::GraphQLInput::Null => None,
                    })
                }
            }
            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let run = |document: &str, variables: serde_json::Value| {
                    let request = necrassrs::Request::new(document)
                        .with_variables(serde_json::from_value(variables).unwrap());
                    serde_json::to_value(futures::executor::block_on(
                        necrassrs::execute(&schema, &request, &dispatcher, &()),
                    )).unwrap()
                };
                assert_eq!(run(r#"{ min: integer(value: -2147483648) max: integer(value: 2147483647) float(value: 2) text(value: "Sheri") boolean(value: true) id(value: "001") numeric: id(value: -42) }"#, serde_json::json!({})),
                    serde_json::json!({"data": {"min": -2147483648i64, "max": 2147483647, "float": 2.0, "text": "Sheri", "boolean": true, "id": "001", "numeric": "-42"}}));
                let document = "query($i: Int!, $f: Float!, $id: ID!) { integer(value: $i) float(value: $f) id(value: $id) }";
                assert_eq!(run("{ nullable nitems required(value: [1, null]) strict(value: 2) }", serde_json::json!({})),
                    serde_json::json!({"data": {"nullable": null, "nitems": null, "required": [1, null], "strict": [2]}}));
                assert_eq!(run("{ nullable(value: [1, null]) nitems(value: 2) required(value: []) strict(value: []) }", serde_json::json!({})),
                    serde_json::json!({"data": {"nullable": [1, null], "nitems": [2], "required": [], "strict": []}}));
                assert_eq!(run("{ nullable(value: null) nitems(value: null) }", serde_json::json!({})),
                    serde_json::json!({"data": {"nullable": null, "nitems": null}}));
                for (variables, expected) in [
                    (serde_json::json!({"i": 1, "f": 1, "id": 42}), serde_json::json!({"integer": 1, "float": 1.0, "id": "42"})),
                    (serde_json::json!({"i": 1.0, "f": 1.5, "id": "00042"}), serde_json::json!({"integer": 1, "float": 1.5, "id": "00042"})),
                    (serde_json::json!({"i": -2147483648.0, "f": 1.5, "id": 42.0}), serde_json::json!({"integer": -2147483648i64, "float": 1.5, "id": "42"})),
                    (serde_json::json!({"i": 2147483647.0, "f": 1.5, "id": u64::MAX}), serde_json::json!({"integer": 2147483647, "float": 1.5, "id": u64::MAX.to_string()})),
                ] {
                    assert_eq!(run(document, variables), serde_json::json!({"data": expected}));
                }
                for document in [
                    "{ integer(value: 2147483648) }", "{ integer(value: -2147483649) }",
                    "{ integer(value: 1.0) }", "{ float(value: true) }",
                    "{ id(value: 1.5) }", "{ boolean(value: 1) }", "{ text(value: 1) }",
                    "{ required(value: null) }", "{ nitems(value: [null]) }", "{ strict(value: [null]) }",
                ] {
                    let response = run(document, serde_json::json!({}));
                    assert!(response.get("data").is_none(), "{document}: {response}");
                    assert!(!response["errors"].as_array().unwrap().is_empty());
                }
                for variables in [
                    serde_json::json!({"i": 2147483648i64, "f": 1, "id": 1}),
                    serde_json::json!({"i": 2147483648.0, "f": 1, "id": 1}),
                    serde_json::json!({"i": -2147483649.0, "f": 1, "id": 1}),
                    serde_json::json!({"i": 1.5, "f": 1, "id": 1}),
                    serde_json::json!({"i": 1, "f": "1", "id": 1}),
                    serde_json::json!({"i": 1, "f": 1, "id": true}),
                    serde_json::json!({"i": 1, "f": 1, "id": 1.5}),
                ] {
                    let response = run(document, variables);
                    assert!(response.get("data").is_none(), "{response}");
                    assert!(!response["errors"].as_array().unwrap().is_empty());
                }
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_preserves_coerced_defaults_presence_and_enum_kinds() {
        let schema = Schema::parse_and_validate(
            r#"
                enum Status { OPEN CLOSED }
                input Filter {
                    status: Status = OPEN
                    optional: Int
                    matrix: [[Int]] = 3
                }
                type Query {
                    inspect(value: Int = 7, raw: Int, filter: Filter = {}): [String!]!
                    echo(status: Status!): Status!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        let consumer = r##"
            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::{GraphQLInput, Resolver};
            use std::sync::atomic::{AtomicUsize, Ordering};

            struct Query;
            static CALLS: AtomicUsize = AtomicUsize::new(0);

            fn presence(value: GraphQLInput<i32>) -> String {
                match value {
                    GraphQLInput::Undefined => "undefined".into(),
                    GraphQLInput::Null => "null".into(),
                    GraphQLInput::Value(value) => value.to_string(),
                }
            }

            impl QueryResolver<()> for Query {}

            impl Resolver<fields::Query::inspect, ()> for Query {
                type Output = Vec<String>;

                async fn resolve(
                    &self, _: &(), args: types::Query::inspect::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    CALLS.fetch_add(1, Ordering::Relaxed);
                    let mut result = vec![presence(args.value), presence(args.raw)];
                    match args.filter {
                        GraphQLInput::Undefined => result.push("undefined".into()),
                        GraphQLInput::Null => result.push("null".into()),
                        GraphQLInput::Value(filter) => {
                            result.push(match filter.status {
                                GraphQLInput::Value(types::Status::OPEN) => "OPEN",
                                GraphQLInput::Value(types::Status::CLOSED) => "CLOSED",
                                GraphQLInput::Null => "null",
                                GraphQLInput::Undefined => "undefined",
                            }.into());
                            result.push(presence(filter.optional));
                            result.push(match filter.matrix {
                                GraphQLInput::Value(value) => format!("{value:?}"),
                                GraphQLInput::Null => "null".into(),
                                GraphQLInput::Undefined => "undefined".into(),
                            });
                        }
                    }
                    Ok(result)
                }
            }

            impl Resolver<fields::Query::echo, ()> for Query {
                type Output = types::Status;

                async fn resolve(
                    &self, _: &(), args: types::Query::echo::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    CALLS.fetch_add(1, Ordering::Relaxed);
                    Ok(args.status)
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let run = |document: &str, variables: serde_json::Value| {
                    let request = necrassrs::Request::new(document)
                        .with_variables(serde_json::from_value(variables).unwrap());
                    serde_json::to_value(futures::executor::block_on(
                        necrassrs::execute(&schema, &request, &dispatcher, &()),
                    )).unwrap()
                };
                for (document, variables, expected) in [
                    ("{ inspect }", serde_json::json!({}),
                        serde_json::json!(["7", "undefined", "OPEN", "undefined", "[Some([Some(3)])]"])),
                    ("{ inspect(value: null, raw: null, filter: null) }", serde_json::json!({}),
                        serde_json::json!(["null", "null", "null"])),
                    ("query($v: Int, $f: Filter) { inspect(value: $v, filter: $f) }", serde_json::json!({}),
                        serde_json::json!(["7", "undefined", "OPEN", "undefined", "[Some([Some(3)])]"])),
                    ("query($v: Int = 9, $f: Filter = {optional: 5, matrix: 4}) { inspect(value: $v, filter: $f) }", serde_json::json!({}),
                        serde_json::json!(["9", "undefined", "OPEN", "5", "[Some([Some(4)])]"])),
                    ("query($f: Filter) { inspect(filter: $f) }", serde_json::json!({"f": {"status": null, "optional": null, "matrix": null}}),
                        serde_json::json!(["7", "undefined", "null", "null", "null"])),
                    ("query($f: Filter) { inspect(filter: $f) }", serde_json::json!({"f": {"status": "CLOSED", "optional": 2, "matrix": [[1, null], null]}}),
                        serde_json::json!(["7", "undefined", "CLOSED", "2", "[Some([Some(1), None]), None]"])),
                ] {
                    assert_eq!(run(document, variables), serde_json::json!({"data": {"inspect": expected}}), "{document}");
                }
                assert_eq!(run("{ echo(status: CLOSED) }", serde_json::json!({})), serde_json::json!({"data": {"echo": "CLOSED"}}));
                assert_eq!(run("query($s: Status!) { echo(status: $s) }", serde_json::json!({"s": "OPEN"})), serde_json::json!({"data": {"echo": "OPEN"}}));
                for (document, variables) in [
                    (r#"{ echo(status: "OPEN") }"#, serde_json::json!({})),
                    ("{ echo(status: UNKNOWN) }", serde_json::json!({})),
                    ("query($s: Status!) { echo(status: $s) }", serde_json::json!({"s": "UNKNOWN"})),
                    ("query($s: Status!) { echo(status: $s) }", serde_json::json!({"s": 1})),
                    ("{ inspect(filter: {unknown: 1}) }", serde_json::json!({})),
                    ("query($f: Filter) { inspect(filter: $f) }", serde_json::json!({"f": {"unknown": 1}})),
                ] {
                    let before = CALLS.load(Ordering::Relaxed);
                    let response = run(document, variables);
                    assert!(response.get("data").is_none(), "{document}: {response}");
                    assert!(!response["errors"].as_array().unwrap().is_empty());
                    assert_eq!(CALLS.load(Ordering::Relaxed), before);
                }
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn embedded_sdl_preserves_definitions_and_extensions_from_multiple_sources() {
        let schema = Schema::builder()
            .parse(
                "schema { query: ReadRoot } type ReadRoot { hello: String! }",
                "root.graphql",
            )
            .parse(
                "extend type ReadRoot { greet(name: String!): String! }",
                "greeting.graphql",
            )
            .build()
            .expect("the test schema must build")
            .validate()
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "embedded.graphql",
                ).unwrap();
                assert_eq!(schema.schema_definition.query.as_ref().unwrap().as_str(), "ReadRoot");
                let root = schema.get_object("ReadRoot").unwrap();
                assert_eq!(root.fields["hello"].ty.to_string(), "String!");
                let greet = &root.fields["greet"];
                assert_eq!(greet.ty.to_string(), "String!");
                assert_eq!(greet.arguments.len(), 1);
                assert_eq!(greet.arguments[0].name.as_str(), "name");
                assert_eq!(greet.arguments[0].ty.to_string(), "String!");
            }
        "#;
        assert_consumer(
            &format!("pub mod generated {{ {generated} }}"),
            consumer,
            true,
        );
    }

    #[test]
    fn generated_dispatch_uses_schema_coordinates_and_preserves_errors() {
        let sdl = "schema { query: ReadRoot } type ReadRoot { greet(who: String!): String! fail: String! pending: String! }";
        let schema = Schema::parse_and_validate(sdl, "schema.graphql")
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use generated::{fields, resolvers::ReadRootResolver, types};
            use necrassrs::{Dispatcher, Resolver};

            struct Query;
            impl ReadRootResolver<()> for Query {}
            impl Resolver<fields::ReadRoot::greet, ()> for Query {
                type Output = String;
                async fn resolve(
                    &self, _: &(), args: types::ReadRoot::greet::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!("Hello, {}", args.who))
                }
            }
            impl Resolver<fields::ReadRoot::fail, ()> for Query {
                type Output = String;
                async fn resolve(
                    &self, _: &(), _: types::ReadRoot::fail::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Err(necrassrs::ResolverError::new("Greeting failed.")
                        .with_extension("code", "GREETING_FAILED"))
                }
            }
            impl Resolver<fields::ReadRoot::pending, ()> for Query {
                type Output = String;
                async fn resolve(
                    &self, _: &(), _: types::ReadRoot::pending::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    unimplemented!()
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let run = |document| {
                    let request = necrassrs::Request::new(document);
                    serde_json::to_value(futures::executor::block_on(
                        necrassrs::execute(&schema, &request, &dispatcher, &())
                    )).unwrap()
                };
                let failed = run("{ problem: fail }");
                assert_eq!(failed["data"], serde_json::Value::Null);
                assert_eq!(failed["errors"][0]["message"], "Greeting failed.");
                assert_eq!(failed["errors"][0]["extensions"]["code"], "GREETING_FAILED");
                assert_eq!(failed["errors"][0]["path"], serde_json::json!(["problem"]));
                assert_eq!(failed["errors"][0]["locations"], serde_json::json!([{ "line": 1, "column": 12 }]));
                assert_eq!(run("{ greeting: greet(who: \"Sheri\") }"),
                    serde_json::json!({ "data": { "greeting": "Hello, Sheri" } }));

                for (parent_type, field, arguments) in [
                    ("Query", "greet", necrassrs::JsonMap::new()),
                    ("ReadRoot", "missing", necrassrs::JsonMap::new()),
                    ("ReadRoot", "greet", necrassrs::JsonMap::new()),
                    ("ReadRoot", "greet", [("who".into(), necrassrs::JsonValue::Null)].into_iter().collect()),
                    ("ReadRoot", "greet", [("who".into(), necrassrs::JsonValue::from(42))].into_iter().collect()),
                ] {
                    assert!(futures::executor::block_on(dispatcher.resolve(
                        &(), necrassrs::FieldCoordinate { parent_type, field }, &arguments,
                    )).is_err());
                }
            }
        "#;
        let source = format!("mod generated {{ {generated} }}");
        assert_consumer(&source, consumer, true);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn selected_unimplemented_field_aborts_dev_and_release_consumers() {
        use std::{fs, os::unix::process::ExitStatusExt, path::Path, process::Command};

        let schema = Schema::parse_and_validate(
            "type Query { hello: String! pending: String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}
            impl necrassrs::Resolver<generated::fields::Query::hello, ()> for Query {
                type Output = String;
                async fn resolve(
                    &self, _: &(), _: generated::types::Query::hello::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(String::from("Hello, Sheri"))
                }
            }
            impl necrassrs::Resolver<generated::fields::Query::pending, ()> for Query {
                type Output = String;
                async fn resolve(
                    &self, _: &(), _: generated::types::Query::pending::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    unimplemented!("Resolver Query.pending is not implemented")
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let document = std::env::args().nth(1).unwrap();
                let request = necrassrs::Request::new(document);
                let response = futures::executor::block_on(
                    necrassrs::execute(&schema, &request, &dispatcher, &()),
                );
                println!("{}", serde_json::to_string(&response).unwrap());
            }
        "#;
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let directory = std::env::temp_dir().join(format!(
            "necrassrs-abort-consumer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&directory).unwrap();
        let runtime = workspace.join("crates/necrassrs").canonicalize().unwrap();
        fs::write(
            directory.join("Cargo.toml"),
            format!(
                r#"
                    [package]
                    name = "necrassrs-abort-consumer"
                    version = "0.0.0"
                    edition = "2024"
                    [workspace]
                    [[bin]]
                    name = "necrassrs-abort-consumer"
                    path = "main.rs"
                    [dependencies]
                    necrassrs = {{ path = {runtime:?} }}
                    futures = "0.3"
                    serde_json = "1.0"
                    [profile.dev]
                    panic = "abort"
                    [profile.release]
                    panic = "abort"
                    [lints.rust]
                    warnings = "deny"
                "#,
            ),
        )
        .unwrap();
        fs::copy(workspace.join("Cargo.lock"), directory.join("Cargo.lock")).unwrap();
        fs::write(
            directory.join("main.rs"),
            format!("mod generated {{ {generated} }}\n{consumer}"),
        )
        .unwrap();
        let target = workspace.join("target/abort-consumer");
        for (profile, output_directory) in [("dev", "debug"), ("release", "release")] {
            let build = Command::new(env!("CARGO"))
                .current_dir(&directory)
                .args(["build", "--offline", "--profile", profile, "--target-dir"])
                .arg(&target)
                .output()
                .expect("Cargo must be available");
            assert!(
                build.status.success(),
                "{}",
                String::from_utf8_lossy(&build.stderr)
            );
            let executable = target
                .join(output_directory)
                .join("necrassrs-abort-consumer");
            let hello = Command::new(&executable)
                .current_dir(&directory)
                .arg("{ hello }")
                .output()
                .unwrap();
            let pending = Command::new(&executable)
                .current_dir(&directory)
                .arg("{ pending }")
                .output()
                .unwrap();
            assert!(
                hello.status.success(),
                "{profile}: {}",
                String::from_utf8_lossy(&hello.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&hello.stdout).unwrap(),
                serde_json::json!({ "data": { "hello": "Hello, Sheri" } }),
            );
            // SIGABRT is 6 on Linux and macOS; a normal panic exit is insufficient.
            assert_eq!(pending.status.signal(), Some(6), "{profile}: {pending:?}");
            assert!(
                pending.stdout.is_empty(),
                "{profile}: execution must not return a response"
            );
            assert!(
                String::from_utf8_lossy(&pending.stderr)
                    .contains("Resolver Query.pending is not implemented"),
                "{profile}: {}",
                String::from_utf8_lossy(&pending.stderr),
            );
        }
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn resolver_return_types_follow_graphql_wrappers() {
        let schema = Schema::parse_and_validate(
            r#"
                enum Status { OPEN CLOSED }
                type Query {
                    intResult: Int!
                    floatResult: Float!
                    stringResult: String!
                    booleanResult: Boolean!
                    idResult: ID!
                    statusResult: Status!
                    nullableStatusResult: Status
                    nullableListResult: [Int]
                    requiredListResult: [Int]!
                    nullableNonNullItemsResult: [Int!]
                    requiredNonNullItemsResult: [Int!]!
                }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let query = schema.get_object("Query").unwrap();
        let cases = [
            ("intResult", quote! { ::core::primitive::i32 }),
            ("floatResult", quote! { ::core::primitive::f64 }),
            ("stringResult", quote! { ::std::string::String }),
            ("booleanResult", quote! { ::core::primitive::bool }),
            ("idResult", quote! { ::necrassrs::Id }),
            ("statusResult", quote! { super::types::r#Status }),
            (
                "nullableStatusResult",
                quote! { ::core::option::Option<super::types::r#Status> },
            ),
            (
                "nullableListResult",
                quote! { ::core::option::Option<::std::vec::Vec<::core::option::Option<::core::primitive::i32>>> },
            ),
            (
                "requiredListResult",
                quote! { ::std::vec::Vec<::core::option::Option<::core::primitive::i32>> },
            ),
            (
                "nullableNonNullItemsResult",
                quote! { ::core::option::Option<::std::vec::Vec<::core::primitive::i32>> },
            ),
            (
                "requiredNonNullItemsResult",
                quote! { ::std::vec::Vec<::core::primitive::i32> },
            ),
        ];

        for (field_name, expected) in cases {
            let field = &query.fields[field_name];
            let actual = super::resolver_return_type(
                &schema,
                query.name.as_str(),
                field_name,
                &field.ty,
                &quote! { super::types },
            )
            .unwrap_or_else(|error| panic!("{field_name}: {error}"));
            assert_eq!(
                normalize_type(actual),
                normalize_type(expected),
                "{field_name}"
            );
        }
    }

    #[test]
    fn generated_types_include_enum_input_and_argument_contracts() {
        let schema = Schema::parse_and_validate(
            r#"
                enum Status { OPEN CLOSED }
                input Nested { name: String! }
                input Filter {
                    required: Boolean!
                    optionalId: ID
                    statuses: [Status]
                    nested: Nested!
                }
                type Query {
                    inspect(
                        status: Status!
                        optionalString: String
                        nullableList: [Int]
                        requiredList: [Int]!
                        filter: Filter
                    ): String!
                }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema)
            .expect("supported input contracts must be generated")
            .to_string();

        for expected in [
            "pub enum r#Status",
            "r#OPEN",
            "r#CLOSED",
            "pub struct r#Nested",
            "pub struct r#Filter",
            "fn _from_graphql_value",
            "as_object",
            "object . get",
            "pub r#required : :: core :: primitive :: bool",
            "pub r#optionalId : :: necrassrs :: GraphQLInput < :: necrassrs :: Id >",
            "pub r#statuses : :: necrassrs :: GraphQLInput",
            "self :: r#Nested :: _from_graphql_value",
            "pub r#status : super :: super :: r#Status",
            "pub r#optionalString : :: necrassrs :: GraphQLInput",
            "pub r#nullableList : :: necrassrs :: GraphQLInput",
            "pub r#requiredList : :: std :: vec :: Vec",
            "pub r#filter : :: necrassrs :: GraphQLInput < super :: super :: r#Filter >",
        ] {
            assert!(
                generated.contains(expected),
                "missing `{expected}` in {generated}"
            );
        }
    }

    #[test]
    fn generated_one_of_types_use_non_null_variant_payloads() {
        let schema = Schema::parse_and_validate(
            r#"
                directive @oneOf on INPUT_OBJECT
                enum Status { OPEN CLOSED }
                input Nested { name: String! }
                input Choice @oneOf {
                    number: Int
                    decimal: Float
                    text: String
                    flag: Boolean
                    id: ID
                    status: Status
                    nested: Nested
                    items: [Int]
                    requiredItems: [Int!]
                    matrix: [[Int!]]
                }
                input Filter { choice: Choice required: Choice! }
                type Query { inspect(choice: Choice, required: Choice!): String! }
            "#,
            "schema.graphql",
        )
        .expect("the OneOf test schema must be valid");
        let generated = super::generate_types(&schema, &crate::relay::RelayPlan::default())
            .expect("OneOf type generation must succeed")
            .to_token_stream();
        let file = syn::parse2::<syn::File>(generated.clone())
            .expect("generated types must be valid Rust syntax");
        let types = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(module) if module.ident == "types" => {
                    module.content.as_ref().map(|(_, items)| items)
                }
                _ => None,
            })
            .expect("generated types module must exist");
        let choice = types
            .iter()
            .find_map(|item| match item {
                syn::Item::Enum(item) if item.ident == "r#Choice" => Some(item),
                _ => None,
            })
            .expect("OneOf Choice must be generated as an enum, not a struct");
        let expected = syn::parse2::<syn::ItemEnum>(quote! {
            #[allow(non_camel_case_types)]
            pub enum r#Choice {
                r#number(::core::primitive::i32),
                r#decimal(::core::primitive::f64),
                r#text(::std::string::String),
                r#flag(::core::primitive::bool),
                r#id(::necrassrs::Id),
                r#status(self::r#Status),
                r#nested(self::r#Nested),
                r#items(::std::vec::Vec<::core::option::Option<::core::primitive::i32>>),
                r#requiredItems(::std::vec::Vec<::core::primitive::i32>),
                r#matrix(::std::vec::Vec<::core::option::Option<::std::vec::Vec<::core::primitive::i32>>>),
            }
        })
        .unwrap();
        assert_eq!(
            choice.to_token_stream().to_string(),
            expected.to_token_stream().to_string(),
            "selected payloads must be non-null while retaining nested list nullability"
        );

        assert_consumer_compiles(
            &generated.to_string(),
            r#"
                pub fn main() {
                    let _ = types::Filter::_from_graphql_value(&necrassrs::JsonValue::Null);
                    let _: types::Choice = types::Choice::number(1);
                    let _: types::Choice = types::Choice::items(vec![Some(1), None]);
                    let _: types::Choice = types::Choice::requiredItems(vec![1]);
                    let _: types::Choice = types::Choice::matrix(vec![None, Some(vec![1])]);
                    let _ = types::Filter {
                        choice: necrassrs::GraphQLInput::Null,
                        required: types::Choice::flag(true),
                    };
                    for choice in [
                        necrassrs::GraphQLInput::Undefined,
                        necrassrs::GraphQLInput::Null,
                        necrassrs::GraphQLInput::Value(types::Choice::text(String::new())),
                    ] {
                        let _ = types::Query::inspect::Args {
                            choice,
                            required: types::Choice::id(necrassrs::Id::from("001")),
                        };
                    }
                }
            "#,
        );
    }

    #[test]
    fn generated_one_of_conversion_requires_one_non_null_known_field() {
        let schema = Schema::parse_and_validate(
            r#"
                directive @oneOf on INPUT_OBJECT
                enum Status { OPEN CLOSED }
                input Nested { name: String! }
                input Choice @oneOf {
                    number: Int
                    status: Status
                    nested: Nested
                    items: [Int]
                    requiredItems: [Int!]
                }
                type Query { inspect(choice: Choice): String! }
            "#,
            "schema.graphql",
        )
        .expect("the OneOf test schema must be valid");
        let generated = super::generate_types(&schema, &crate::relay::RelayPlan::default())
            .expect("OneOf type generation must succeed")
            .to_token_stream()
            .to_string();
        assert_consumer(
            &generated,
            r#"
                macro_rules! json {
                    ($($tokens:tt)*) => {
                        serde_json::from_value::<necrassrs::JsonValue>(
                            serde_json::json!($($tokens)*),
                        ).unwrap()
                    };
                }

                fn main() {
                    let value = types::Choice::_from_graphql_value(&json!({"number": 7}));
                    assert!(matches!(value, Ok(types::Choice::number(7))));
                    let value = types::Choice::_from_graphql_value(&json!({"status": "OPEN"}));
                    assert!(matches!(value, Ok(types::Choice::status(types::Status::OPEN))));
                    let value = types::Choice::_from_graphql_value(&json!({"nested": {"name": "Sheri"}}));
                    let Ok(types::Choice::nested(nested)) = value else {
                        panic!("nested input must select its variant");
                    };
                    assert_eq!(nested.name, "Sheri");
                    let value = types::Choice::_from_graphql_value(&json!({"items": [1, null, 2]}));
                    let Ok(types::Choice::items(items)) = value else {
                        panic!("nullable list items must be preserved");
                    };
                    assert_eq!(items, vec![Some(1), None, Some(2)]);

                    for invalid in [
                        json!(null), json!([]), json!({}),
                        json!({"number": null}), json!({"unknown": 1}),
                        json!({"number": 1, "status": "OPEN"}),
                        json!({"number": 1, "status": null}),
                        json!({"number": "wrong"}), json!({"status": "UNKNOWN"}),
                        json!({"nested": {}}), json!({"requiredItems": [null]}),
                    ] {
                        assert!(
                            types::Choice::_from_graphql_value(&invalid).is_err(),
                            "invalid OneOf input was accepted: {invalid}",
                        );
                    }
                }
            "#,
            true,
        );
    }

    #[test]
    fn generated_recursive_inputs_box_fields_and_convert_finite_values() {
        let schema = Schema::parse_and_validate(
            r#"
                input Node {
                    next: Node
                    choice: Choice
                    children: [Node!]
                }
                input Choice @oneOf { number: Int node: Node }
                type Query { inspect(input: Node): String! }
            "#,
            "schema.graphql",
        )
        .expect("the recursive input schema must be valid");
        let generated = super::generate_types(&schema, &crate::relay::RelayPlan::default())
            .expect("recursive input type generation must succeed")
            .to_token_stream()
            .to_string();
        assert_consumer(
            &generated,
            r##"
                use necrassrs::GraphQLInput;
                use types::{Choice, Node};

                fn parse_node(source: &str) -> Node {
                    let value = serde_json::from_str::<necrassrs::JsonValue>(source).unwrap();
                    Node::_from_graphql_value(&value)
                        .unwrap_or_else(|_| panic!("finite input must convert: {source}"))
                }

                fn main() {
                    let node = parse_node("{}");
                    let next: GraphQLInput<Box<Node>> = node.next;
                    let choice: GraphQLInput<Box<Choice>> = node.choice;
                    let children: GraphQLInput<Vec<Node>> = node.children;
                    assert!(matches!(next, GraphQLInput::Undefined));
                    assert!(matches!(choice, GraphQLInput::Undefined));
                    assert!(matches!(children, GraphQLInput::Undefined));

                    let node = parse_node(r#"{"next":null,"choice":null,"children":null}"#);
                    assert!(matches!(node.next, GraphQLInput::Null));
                    assert!(matches!(node.choice, GraphQLInput::Null));
                    assert!(matches!(node.children, GraphQLInput::Null));

                    let node = parse_node(r#"{
                        "next": {},
                        "choice": {"node": {"choice": {"number": 7}}},
                        "children": [{}]
                    }"#);
                    let GraphQLInput::Value(next) = node.next else {
                        panic!("supplied next must retain its presence");
                    };
                    let next: Box<Node> = next;
                    assert!(matches!(next.next, GraphQLInput::Undefined));
                    let GraphQLInput::Value(choice) = node.choice else {
                        panic!("supplied choice must retain its presence");
                    };
                    let Choice::node(inner) = *choice else {
                        panic!("OneOf must select the recursive node variant");
                    };
                    let inner: Box<Node> = inner;
                    let GraphQLInput::Value(choice) = inner.choice else {
                        panic!("nested choice must convert");
                    };
                    assert!(matches!(*choice, Choice::number(7)));
                    let GraphQLInput::Value(children) = node.children else {
                        panic!("supplied children must convert without boxing list items");
                    };
                    let children: Vec<Node> = children;
                    assert_eq!(children.len(), 1);
                    assert!(matches!(children[0].next, GraphQLInput::Undefined));

                    let args = types::Query::inspect::Args {
                        input: GraphQLInput::Value(parse_node("{}")),
                    };
                    let _: GraphQLInput<Node> = args.input;
                }
            "##,
            true,
        );
    }

    #[test]
    fn generated_dispatch_serializes_id_results_as_strings() {
        let schema = Schema::parse_and_validate("type Query { id: ID! }", "schema.graphql")
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use necrassrs::{Dispatcher, Resolver};

            pub struct Query(&'static str);
            impl resolvers::QueryResolver<()> for Query {}
            impl Resolver<fields::Query::id, ()> for Query {
                type Output = necrassrs::Id;

                async fn resolve(
                    &self, _: &(), _: types::Query::id::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(necrassrs::Id::from(self.0))
                }
            }

            fn main() {
                for expected in ["001", "", "Sheri"] {
                    let dispatcher = dispatch::SchemaDispatcher::new(Query(expected));
                    let actual = futures::executor::block_on(dispatcher.resolve(
                        &(),
                        necrassrs::FieldCoordinate { parent_type: "Query", field: "id" },
                        &necrassrs::JsonMap::new(),
                    )).unwrap_or_else(|_| panic!("ID result conversion must succeed"));
                    let necrassrs::ResolvedValue::Json(actual) = actual else {
                        panic!("ID result must be a JSON leaf");
                    };
                    assert_eq!(actual, necrassrs::JsonValue::from(expected));
                }
            }
        "#;

        assert_consumer(&generated, consumer, true);
    }

    #[test]
    fn generated_dispatch_serializes_enum_results_as_graphql_names() {
        let schema = Schema::parse_and_validate(
            "enum Status { OPEN CLOSED } type Query { status: Status! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use necrassrs::{Dispatcher, Resolver};

            pub struct Query(bool);
            impl resolvers::QueryResolver<()> for Query {}
            impl Resolver<fields::Query::status, ()> for Query {
                type Output = types::Status;

                async fn resolve(
                    &self, _: &(), _: types::Query::status::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(if self.0 { types::Status::OPEN } else { types::Status::CLOSED })
                }
            }

            fn main() {
                for (open, expected) in [(true, "OPEN"), (false, "CLOSED")] {
                    let dispatcher = dispatch::SchemaDispatcher::new(Query(open));
                    let actual = futures::executor::block_on(dispatcher.resolve(
                        &(),
                        necrassrs::FieldCoordinate { parent_type: "Query", field: "status" },
                        &necrassrs::JsonMap::new(),
                    )).unwrap_or_else(|_| panic!("enum result conversion must succeed"));
                    let necrassrs::ResolvedValue::Json(actual) = actual else {
                        panic!("enum result must be a JSON leaf");
                    };
                    assert_eq!(actual, necrassrs::JsonValue::from(expected));
                }
            }
        "#;

        assert_consumer(&generated, consumer, true);
    }

    #[test]
    fn generated_float_list_error_preserves_nullable_items_and_index_path() {
        let schema = Schema::parse_and_validate("type Query { values: [Float] }", "schema.graphql")
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use generated::{fields, resolvers::QueryResolver, types};
            use necrassrs::Resolver;

            struct Query(f64);
            impl QueryResolver<()> for Query {}
            impl Resolver<fields::Query::values, ()> for Query {
                type Output = Option<Vec<Option<f64>>>;

                async fn resolve(
                    &self, _: &(), _: types::Query::values::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(Some(vec![Some(1.5), Some(self.0), Some(2.5)]))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(
                    generated::SDL, "schema.graphql",
                ).unwrap();
                let request = necrassrs::Request::new("{ numbers: values }");

                for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                    let dispatcher = generated::dispatch::SchemaDispatcher::new(Query(value));
                    let response = futures::executor::block_on(
                        necrassrs::execute(&schema, &request, &dispatcher, &()),
                    );
                    let response = serde_json::to_value(response).unwrap();

                    assert_eq!(
                        response["data"],
                        serde_json::json!({ "numbers": [1.5, null, 2.5] }),
                        "non-finite Float {value}: {response}",
                    );
                    let errors = response["errors"].as_array().expect("an item error is required");
                    assert_eq!(errors.len(), 1);
                    assert_eq!(errors[0]["path"], serde_json::json!(["numbers", 1]));
                    assert!(errors[0]["message"].as_str().is_some_and(|message| !message.is_empty()));
                }
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    const FLOAT_RESULT_CONSUMER: &str = r#"
        use necrassrs::{Dispatcher, Resolver};

        pub struct Query(f64);
        impl resolvers::QueryResolver<()> for Query {}
        impl Resolver<fields::Query::value, ()> for Query {
            type Output = f64;

            async fn resolve(
                &self, _: &(), _: types::Query::value::Args,
            ) -> Result<Self::Output, necrassrs::ResolverError> {
                Ok(self.0)
            }
        }

        fn resolve(value: f64) -> Result<necrassrs::ResolvedValue, necrassrs::ResolverError> {
            let dispatcher = dispatch::SchemaDispatcher::new(Query(value));
            futures::executor::block_on(dispatcher.resolve(
                &(),
                necrassrs::FieldCoordinate { parent_type: "Query", field: "value" },
                &necrassrs::JsonMap::new(),
            ))
        }
    "#;

    #[test]
    fn generated_dispatch_serializes_finite_float_results() {
        let schema = Schema::parse_and_validate("type Query { value: Float! }", "schema.graphql")
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("Float results must be supported");
        let main = r#"
            fn main() {
                for value in [0.0, -0.0, 1.5, -2.5, f64::MIN, f64::MAX] {
                    let actual = resolve(value)
                        .unwrap_or_else(|_| panic!("finite Float {value} must succeed"));
                    let necrassrs::ResolvedValue::Json(actual) = actual else {
                        panic!("finite Float must be a JSON leaf");
                    };
                    assert!(actual.is_number(), "finite Float {value} must be a JSON number");
                    assert_eq!(actual, necrassrs::JsonValue::from(value));
                }
            }
        "#;

        assert_consumer(&generated, &format!("{FLOAT_RESULT_CONSUMER}{main}"), true);
    }

    #[test]
    fn generated_dispatch_rejects_non_finite_float_results() {
        let schema = Schema::parse_and_validate("type Query { value: Float! }", "schema.graphql")
            .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("Float results must be supported");
        let main = r#"
            fn main() {
                for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                    assert!(
                        matches!(resolve(value), Ok(necrassrs::ResolvedValue::Error(_))),
                        "non-finite Float {value} must retain a conversion error",
                    );
                }
            }
        "#;

        assert_consumer(&generated, &format!("{FLOAT_RESULT_CONSUMER}{main}"), true);
    }

    fn assert_generated_result_cases(
        definition: &str,
        result_type: &str,
        rust_type: &str,
        cases: &[(&str, Option<&str>)],
    ) {
        let schema = Schema::parse_and_validate(
            format!("{definition} type Query {{ value: {result_type} }}"),
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let arms = cases
            .iter()
            .enumerate()
            .map(|(index, (value, _))| format!("{index} => {value},"))
            .collect::<String>();
        let assertions = cases
            .iter()
            .enumerate()
            .map(|(index, (_, expected))| {
                let assertion = match expected {
                    Some(expected) => format!(
                        "assert!(actual.get(\"errors\").is_none(), \"case {index}: {{actual}}\");
                         assert_eq!(actual[\"data\"][\"value\"], serde_json::json!({expected}));"
                    ),
                    None => format!(
                        "assert_eq!(actual[\"errors\"].as_array().unwrap().len(), 1, \"case {index}\");"
                    ),
                };
                format!(
                    "let dispatcher = dispatch::SchemaDispatcher::new(Query({index}));
                     let actual = futures::executor::block_on(necrassrs::execute(
                         &schema, &request, &dispatcher, &(),
                     ));
                     let actual = serde_json::to_value(actual).unwrap();
                     {assertion}"
                )
            })
            .collect::<String>();
        let consumer = format!(
            "use necrassrs::Resolver;
             pub struct Query(usize);
             impl resolvers::QueryResolver<()> for Query {{}}
             impl Resolver<fields::Query::value, ()> for Query {{
                 type Output = {rust_type};

                 async fn resolve(
                     &self, _: &(), _: types::Query::value::Args,
                 ) -> Result<Self::Output, necrassrs::ResolverError> {{
                     Ok(match self.0 {{ {arms} _ => unreachable!() }})
                 }}
             }}
             fn main() {{
                 let schema = necrassrs::Schema::parse_and_validate(SDL, \"schema.graphql\").unwrap();
                 let request = necrassrs::Request::new(\"{{ value }}\");
                 {assertions}
             }}"
        );

        assert_consumer(&generated, &consumer, true);
    }

    #[test]
    fn generated_result_wrappers_preserve_nullable_id_values() {
        assert_generated_result_cases(
            "",
            "ID",
            "Option<necrassrs::Id>",
            &[
                ("None", Some("null")),
                ("Some(necrassrs::Id::from(\"001\"))", Some("\"001\"")),
            ],
        );
    }

    #[test]
    fn generated_result_wrappers_preserve_nullable_enum_values() {
        assert_generated_result_cases(
            "enum Status { OPEN CLOSED }",
            "Status",
            "Option<types::Status>",
            &[
                ("None", Some("null")),
                ("Some(types::Status::OPEN)", Some("\"OPEN\"")),
                ("Some(types::Status::CLOSED)", Some("\"CLOSED\"")),
            ],
        );
    }

    #[test]
    fn generated_result_wrappers_preserve_id_list_nullability() {
        for (result_type, rust_type, cases) in [
            (
                "[ID]",
                "Option<Vec<Option<necrassrs::Id>>>",
                vec![
                    ("None", Some("null")),
                    ("Some(vec![])", Some("[]")),
                    (
                        "Some(vec![Some(necrassrs::Id::from(\"001\")), None])",
                        Some("[\"001\", null]"),
                    ),
                ],
            ),
            (
                "[ID]!",
                "Vec<Option<necrassrs::Id>>",
                vec![
                    ("vec![]", Some("[]")),
                    (
                        "vec![Some(necrassrs::Id::from(\"001\")), None]",
                        Some("[\"001\", null]"),
                    ),
                ],
            ),
            (
                "[ID!]",
                "Option<Vec<necrassrs::Id>>",
                vec![
                    ("None", Some("null")),
                    ("Some(vec![])", Some("[]")),
                    (
                        "Some(vec![necrassrs::Id::from(\"001\")])",
                        Some("[\"001\"]"),
                    ),
                ],
            ),
            (
                "[ID!]!",
                "Vec<necrassrs::Id>",
                vec![
                    ("vec![]", Some("[]")),
                    ("vec![necrassrs::Id::from(\"001\")]", Some("[\"001\"]")),
                ],
            ),
        ] {
            assert_generated_result_cases("", result_type, rust_type, &cases);
        }
    }

    #[test]
    fn generated_result_wrappers_convert_nested_enum_lists() {
        assert_generated_result_cases(
            "enum Status { OPEN CLOSED }",
            "[[Status]]",
            "Option<Vec<Option<Vec<Option<types::Status>>>>>",
            &[
                ("None", Some("null")),
                ("Some(vec![])", Some("[]")),
                (
                    "Some(vec![None, Some(vec![]), Some(vec![Some(types::Status::OPEN), None, Some(types::Status::CLOSED)])])",
                    Some("[null, [], [\"OPEN\", null, \"CLOSED\"]]"),
                ),
            ],
        );
    }

    #[test]
    fn generated_result_wrappers_validate_nullable_float_values() {
        assert_generated_result_cases(
            "",
            "Float",
            "Option<f64>",
            &[
                ("None", Some("null")),
                ("Some(1.5)", Some("1.5")),
                ("Some(f64::NAN)", None),
                ("Some(f64::INFINITY)", None),
                ("Some(f64::NEG_INFINITY)", None),
            ],
        );
    }

    #[test]
    fn generated_result_wrappers_validate_float_list_items() {
        assert_generated_result_cases(
            "",
            "[Float!]!",
            "Vec<f64>",
            &[
                ("vec![]", Some("[]")),
                ("vec![1.5, -2.5]", Some("[1.5, -2.5]")),
                ("vec![1.5, f64::NAN]", None),
                ("vec![1.5, f64::INFINITY]", None),
                ("vec![1.5, f64::NEG_INFINITY]", None),
            ],
        );
        assert_generated_result_cases(
            "",
            "[[Float]]",
            "Option<Vec<Option<Vec<Option<f64>>>>>",
            &[
                (
                    "Some(vec![None, Some(vec![Some(1.5), None])])",
                    Some("[null, [1.5, null]]"),
                ),
                ("Some(vec![Some(vec![Some(1.5), Some(f64::NAN)])])", None),
            ],
        );
    }

    #[test]
    fn generated_dispatch_converts_non_null_leaf_arguments() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("", "Int!", &["as_i64", "i32"]),
            ("", "Float!", &["as_f64"]),
            ("", "String!", &["as_str"]),
            ("", "Boolean!", &["as_bool"]),
            ("", "ID!", &["necrassrs :: Id", "as_i64"]),
            (
                "enum Status { OPEN CLOSED }",
                "Status!",
                &["r#OPEN", "r#CLOSED"],
            ),
        ];

        for (definition, argument_type, expected) in cases {
            let schema = Schema::parse_and_validate(
                format!("{definition}\ntype Query {{ inspect(value: {argument_type}): String! }}"),
                "schema.graphql",
            )
            .unwrap_or_else(|error| panic!("{argument_type}: {error}"));
            let generated = super::generate_dispatch(
                &schema,
                &crate::directives::DirectiveConfig::default(),
                &[],
                &crate::relay::RelayPlan::default(),
            )
            .unwrap_or_else(|error| panic!("{argument_type}: {error}"))
            .to_token_stream()
            .to_string();

            for token in *expected {
                assert!(
                    generated.contains(token),
                    "{argument_type}: missing `{token}` in {generated}"
                );
            }
        }
    }

    #[test]
    fn generated_dispatch_preserves_nullable_argument_presence() {
        let schema = Schema::parse_and_validate(
            "type Query { inspect(value: Int): String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate_dispatch(
            &schema,
            &crate::directives::DirectiveConfig::default(),
            &[],
            &crate::relay::RelayPlan::default(),
        )
        .expect("nullable arguments must be supported")
        .to_token_stream()
        .to_string();

        for expected in [
            "GraphQLInput :: Undefined",
            "GraphQLInput :: Null",
            "GraphQLInput :: Value",
            "as_i64",
        ] {
            assert!(
                generated.contains(expected),
                "missing `{expected}` in {generated}"
            );
        }
    }

    #[test]
    fn generated_dispatch_converts_list_container_and_item_nullability() {
        let cases = [
            ("[Int]", true, true, "as_i64", 1),
            ("[Int]!", false, true, "as_i64", 1),
            ("[Int!]", true, false, "as_i64", 1),
            ("[Int!]!", false, false, "as_i64", 1),
            ("[[Boolean!]!]!", false, false, "as_bool", 2),
        ];

        for (argument_type, nullable_container, nullable_item, leaf, list_depth) in cases {
            let schema = Schema::parse_and_validate(
                format!("type Query {{ inspect(value: {argument_type}): String! }}"),
                "schema.graphql",
            )
            .unwrap_or_else(|error| panic!("{argument_type}: {error}"));
            let generated = super::generate_dispatch(
                &schema,
                &crate::directives::DirectiveConfig::default(),
                &[],
                &crate::relay::RelayPlan::default(),
            )
            .unwrap_or_else(|error| panic!("{argument_type}: {error}"))
            .to_token_stream()
            .to_string();

            assert!(
                generated.matches("as_array").count() >= list_depth,
                "{argument_type}: missing recursive list conversion in {generated}"
            );
            assert!(
                generated.contains(leaf),
                "{argument_type}: missing `{leaf}` in {generated}"
            );
            assert_eq!(
                generated.contains("GraphQLInput :: Undefined"),
                nullable_container,
                "{argument_type}: incorrect container presence conversion in {generated}"
            );
            if nullable_item {
                assert!(
                    generated.contains("Some") && generated.contains("None"),
                    "{argument_type}: nullable items must produce Option values in {generated}"
                );
            }
        }
    }

    #[test]
    fn generated_paths_preserve_case_boundaries_and_escape_rust_names() {
        let schema = Schema::parse_and_validate(
            r#"
                type Query {
                    hello(name: String!): String!
                    Hello(name: String!): String!
                    type(self: String!, _self: String!, _: String!, gen: String!): String!
                    self(name: String!): String!
                    _self(name: String!): String!
                    Args(name: String!): String!
                }
                type A_B { c(name: String!): String! }
                type A { B_c(name: String!): String! }
                type self { super(crate: String!, Self: String!): String! }
                type _self { super(crate: String!, Self: String!): String! }
                type User { hello(name: String!): String! }
                type user { hello(name: String!): String! }
                type UserResolver { hello(name: String!): String! }
            "#,
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            #[allow(non_camel_case_types)]
            mod resolvers {
                pub struct A_B;
                pub struct A;
                pub struct _self;
                pub struct __self;
                pub struct User;
                pub struct user;
                pub struct UserResolver;
            }

            use generated::types;

            pub struct Query;
            pub struct Context;

            impl generated::resolvers::QueryResolver<Context> for Query {}

            pub fn check() {
                let _ = generated::SDL;
                let _ = generated::dispatch::SchemaDispatcher::new(Query);
                let _: String = types::Query::hello::Args { name: String::new() }.name;
                let _: String = types::Query::Hello::Args { name: String::new() }.name;
                let _ = types::Query::r#type::Args {
                    _self: String::new(), __self: String::new(),
                    __: String::new(), r#gen: String::new(),
                };
                let _ = types::Query::_self::Args { name: String::new() };
                let _ = types::Query::__self::Args { name: String::new() };
                let _ = types::Query::Args::Args { name: String::new() };
                let _ = types::A_B::c::Args { name: String::new() };
                let _ = types::A::B_c::Args { name: String::new() };
                let _ = types::_self::_super::Args { _crate: String::new(), _Self: String::new() };
                let _ = types::__self::_super::Args { _crate: String::new(), _Self: String::new() };
            }
        "#;

        assert_consumer_compiles(&format!("mod generated {{ {generated} }}"), consumer);
    }

    const HELLO_CONSUMER: &str = r#"
        pub struct Query;
        impl resolvers::QueryResolver<()> for Query {}
        impl necrassrs::Resolver<fields::Query::hello, ()> for Query {
            type Output = String;

            async fn resolve(
                &self, _: &(), _: types::Query::hello::Args,
            ) -> Result<Self::Output, necrassrs::ResolverError> {
                Ok(String::from("Hello, Sheri"))
            }
        }
    "#;

    #[test]
    fn renamed_or_removed_field_rejects_existing_resolver_implementation() {
        for (sdl, compatible) in [
            ("type Query { hello: String! ping: String! }", true),
            ("type Query { greet: String! ping: String! }", false),
            ("type Query { ping: String! }", false),
        ] {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql")
                .expect("the test schema must be valid");
            let generated = super::generate(&schema).expect("generation must succeed");
            if compatible {
                assert_consumer_compiles(&generated, HELLO_CONSUMER);
            } else {
                assert_consumer_fails(&generated, HELLO_CONSUMER, "E0425");
            }
        }
    }

    #[test]
    fn renamed_or_removed_argument_rejects_existing_argument_access() {
        let consumer = r#"
            pub struct Query;
            impl resolvers::QueryResolver<()> for Query {}
            impl necrassrs::Resolver<fields::Query::hello, ()> for Query {
                type Output = String;

                async fn resolve(
                    &self, _: &(), args: types::Query::hello::Args,
                ) -> Result<Self::Output, necrassrs::ResolverError> {
                    Ok(format!("Hello, {}", args.name))
                }
            }
        "#;
        for (sdl, compatible) in [
            ("type Query { hello(name: String!): String! }", true),
            ("type Query { hello(who: String!): String! }", false),
            ("type Query { hello: String! }", false),
        ] {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql")
                .expect("the test schema must be valid");
            let generated = super::generate(&schema).expect("generation must succeed");
            if compatible {
                assert_consumer_compiles(&generated, consumer);
            } else {
                assert_consumer_fails(&generated, consumer, "E0609");
            }
        }
    }

    #[test]
    fn added_field_preserves_existing_partial_implementation() {
        for sdl in [
            "type Query { hello: String! }",
            "type Query { hello: String! ping: String! }",
        ] {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql")
                .expect("the test schema must be valid");
            let generated = super::generate(&schema).expect("generation must succeed");
            assert_consumer_compiles(&generated, HELLO_CONSUMER);
        }
    }

    fn assert_consumer_compiles(generated: &str, consumer: &str) {
        assert_consumer(generated, consumer, false);
    }

    fn assert_consumer_fails(generated: &str, consumer: &str, error_code: &str) {
        let output = compile_consumer(generated, consumer, None);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "expected compilation to fail with {error_code}"
        );
        let diagnostics: Vec<serde_json::Value> = stderr
            .lines()
            .map(|line| serde_json::from_str(line).expect("rustc must emit JSON diagnostics"))
            .collect();
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic["level"] == "error" && diagnostic["code"]["code"] == error_code
            }),
            "expected {error_code}, got:\n{stderr}",
        );
    }

    fn assert_consumer(generated: &str, consumer: &str, run: bool) {
        let executable = std::env::temp_dir().join(format!(
            "necrassrs-consumer-{}-{}{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::env::consts::EXE_SUFFIX,
        ));
        let output = compile_consumer(generated, consumer, run.then_some(executable.as_path()));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if run {
            let result = std::process::Command::new(&executable).output();
            std::fs::remove_file(&executable).unwrap();
            let output = result.expect("the compiled consumer must run");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn compile_consumer(
        generated: &str,
        consumer: &str,
        executable: Option<&std::path::Path>,
    ) -> std::process::Output {
        use std::{
            io::Write,
            path::Path,
            process::{Command, Stdio},
        };

        // ponytail: serialize shared Cargo artifact access; isolate target directories if throughput matters.
        static COMPILATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _compilation = COMPILATION
            .lock()
            .unwrap_or_else(|error| error.into_inner());

        let build = Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "--offline",
                "--message-format=json",
                "--manifest-path",
            ])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../necrassrs/Cargo.toml"))
            .output()
            .expect("Cargo must be available");
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let artifacts: Vec<_> = String::from_utf8(build.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|message| message["reason"] == "compiler-artifact")
            .collect();
        let mut compiler = Command::new("rustc");
        // Cargo's intermediate artifact layout varies between toolchain versions.
        let directories: std::collections::BTreeSet<_> = artifacts
            .iter()
            .flat_map(|artifact| artifact["filenames"].as_array().unwrap())
            .filter_map(|filename| filename.as_str())
            .filter_map(|filename| Path::new(filename).parent())
            .collect();
        for directory in directories {
            compiler
                .arg("-L")
                .arg(format!("dependency={}", directory.display()));
        }
        for name in ["necrassrs", "futures", "serde_json"] {
            let artifact = artifacts
                .iter()
                .find(|message| message["target"]["name"] == name)
                .expect("Cargo must report each consumer dependency");
            let library = artifact["filenames"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|name| name.as_str())
                .find(|name| name.ends_with(".rlib"))
                .expect("Cargo must report the library artifact");
            compiler.arg("--extern").arg(format!("{name}={library}"));
        }
        if let Some(executable) = executable {
            compiler.arg("-o").arg(executable);
        } else {
            compiler.args(["--crate-type=lib", "--emit=metadata", "-o", "-"]);
        }
        let mut rustc = compiler
            .args([
                "--edition=2024",
                "--deny=warnings",
                "--error-format=json",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("rustc must be available");
        write!(rustc.stdin.take().unwrap(), "{generated}\n{consumer}").unwrap();
        rustc.wait_with_output().unwrap()
    }

    #[test]
    fn generated_field_identities_reuse_argument_types() {
        let schema = Schema::parse_and_validate(
            "type Query { hello(name: String!): String! ping: String! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("generation must succeed");
        let consumer = r#"
            use generated::{
                dispatch::SchemaDispatcher,
                fields,
                resolvers::QueryResolver,
                types,
            };
            use necrassrs::Field;

            struct Query;

            impl QueryResolver<()> for Query {}

            fn assert_field<F: Field<Args = types::Query::hello::Args>>() {}

            fn main() {
                assert_field::<fields::Query::hello>();

                let args = types::Query::hello::Args {
                    name: String::from("Sheri"),
                };
                assert_eq!(args.name, "Sheri");

                let _: <fields::Query::ping as Field>::Args =
                    types::Query::ping::Args {};

                let _ = generated::SDL;
                let _ = SchemaDispatcher::new(Query);
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_subscription_contract_and_dispatch_compile() {
        let schema = Schema::parse_and_validate(
            "type Query { ping: Int! } type Subscription { count: Int! }",
            "schema.graphql",
        )
        .expect("the test schema must be valid");
        let generated = super::generate(&schema).expect("subscription generation must succeed");
        let consumer = r#"
            use generated::{
                dispatch::SchemaDispatcher,
                fields,
                resolvers::{QueryResolver, SubscriptionResolver},
                types,
            };
            use necrassrs::{
                Dispatcher, Resolver, ResolverError, SourceEvent, SourceStream, Subscriber,
            };

            struct Query;
            struct Subscription;

            impl QueryResolver<()> for Query {}
            impl SubscriptionResolver<()> for Subscription {}

            impl Resolver<fields::Query::ping, ()> for Query {
                type Output = i32;

                async fn resolve(
                    &self,
                    _: &(),
                    _: types::Query::ping::Args,
                ) -> Result<Self::Output, ResolverError> {
                    Ok(1)
                }
            }

            impl Subscriber<fields::Subscription::count, ()> for Subscription {
                type Output = i32;

                async fn resolve<'a>(
                    &'a self,
                    _: &'a (),
                    _: types::Subscription::count::Args,
                ) -> Result<SourceStream<'a, Self::Output>, ResolverError> {
                    Ok(SourceStream::from_stream(futures::stream::iter([
                        SourceEvent::Value(1),
                    ])))
                }
            }

            fn require_dispatcher(value: impl Dispatcher<()>) {
                let _ = value;
            }

            fn main() {
                let _ = generated::SDL;
                require_dispatcher(SchemaDispatcher::new(Query, Subscription));
            }
        "#;

        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn stored_field_classification_distinguishes_roots_arguments_and_composites() {
        let schema = Schema::parse_and_validate(
            r#"
                schema { query: RootQuery mutation: RootMutation subscription: RootSub }
                scalar Custom
                enum Role { ADMIN MEMBER }
                interface Node { id: ID! }
                union Any = Operator
                type RootQuery { leaf: String! op: Operator }
                type RootMutation { leaf: Int! }
                type RootSub { leaf: Boolean! }
                type Operator implements Node {
                    id: ID!
                    codename: String
                    roles: [Role!]!
                    tags: [[String]]
                    custom: Custom!
                    withArg(flag: Boolean): String!
                    selfRef: Operator
                    nodeRef: Node
                    anyRef: Any
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let roots = super::root_type_names(&schema);
        let check = |ty: &str, field: &str| {
            let def = schema.type_field(ty, field).unwrap();
            super::is_stored_field(&schema, ty, def, &roots)
        };
        assert!(!check("RootQuery", "leaf"));
        assert!(!check("RootQuery", "op"));
        assert!(!check("RootMutation", "leaf"));
        assert!(!check("RootSub", "leaf"));
        assert!(check("Operator", "id"));
        assert!(check("Operator", "codename"));
        assert!(check("Operator", "roles"));
        assert!(check("Operator", "tags"));
        assert!(check("Operator", "custom"));
        assert!(!check("Operator", "withArg"));
        assert!(!check("Operator", "selfRef"));
        assert!(!check("Operator", "nodeRef"));
        assert!(!check("Operator", "anyRef"));
    }

    #[test]
    fn generated_consumer_resolves_stored_fields_and_child_selection_end_to_end() {
        let schema = Schema::parse_and_validate(
            r#"
                scalar Tag
                enum Role { FIELD COMMAND }
                type Operator {
                    id: ID!
                    codename: String!
                    nickname: String
                    roles: [Role!]!
                    tags: [Tag]
                    score: Float!
                }
                type Query {
                    operator(codename: String!, failId: Boolean! = false, failNick: Boolean! = false, omitId: Boolean! = false): Operator
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        let consumer = r##"
            mod resolvers {
                use necrassrs::{JsonValue, Scalar, ScalarError, ScalarLiteral};
                pub struct Tag(pub String);
                impl Scalar for Tag {
                    fn parse_literal(_: &ScalarLiteral) -> Result<Self, ScalarError> { Err(ScalarError::new("unused")) }
                    fn parse_value(_: &JsonValue) -> Result<Self, ScalarError> { Err(ScalarError::new("unused")) }
                    fn serialize(&self) -> Result<JsonValue, ScalarError> { Ok(JsonValue::from(self.0.as_str())) }
                }
                pub struct Operator {
                    pub id: necrassrs::Stored<necrassrs::Id>,
                    pub codename: String,
                    pub nickname: necrassrs::Stored<Option<String>>,
                    pub roles: Vec<crate::generated::types::Role>,
                    pub tags: Option<Vec<Option<Tag>>>,
                    pub score: f64,
                }
            }
            use generated::{fields, types};
            use necrassrs::{Field, Resolver, ResolverError, Stored};
            use std::sync::atomic::{AtomicUsize, Ordering};

            struct Query;
            struct Context { id_fetches: AtomicUsize }
            impl generated::resolvers::QueryResolver<Context> for Query {}

            impl Resolver<fields::Query::operator, Context> for Query {
                type Output = Option<resolvers::Operator>;
                async fn resolve(
                    &self,
                    context: &Context,
                    args: <fields::Query::operator as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    let id = if args.omitId {
                        Stored::Unselected
                    } else if args.selection().contains::<fields::Operator::id>() {
                        context.id_fetches.fetch_add(1, Ordering::Relaxed);
                        if args.failId {
                            Stored::Error(ResolverError::new("Operator id unavailable").with_extension("code", "NO_ID"))
                        } else {
                            Stored::Value(necrassrs::Id::from("op-7"))
                        }
                    } else {
                        Stored::Unselected
                    };
                    let nickname = if args.failNick {
                        Stored::Error(ResolverError::new("Nick unavailable").with_extension("code", "NO_NICK"))
                    } else {
                        Stored::Value(Some(String::from("Detective")))
                    };
                    Ok(Some(resolvers::Operator {
                        id,
                        codename: args.codename,
                        nickname,
                        roles: vec![types::Role::COMMAND],
                        tags: Some(vec![Some(resolvers::Tag(String::from("alpha"))), None]),
                        score: 9.5,
                    }))
                }
            }

            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let ctx = Context { id_fetches: AtomicUsize::new(0) };

                // 1. Unselected id skips fetch and succeeds.
                let r1 = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ operator(codename: \"Reed\") { codename roles tags score } }"), &dispatcher, &ctx,
                ))).unwrap();
                assert_eq!(ctx.id_fetches.load(Ordering::Relaxed), 0);
                assert_eq!(r1, serde_json::json!({ "data": { "operator": { "codename": "Reed", "roles": ["COMMAND"], "tags": ["alpha", null], "score": 9.5 } } }));

                // 2. Failed nullable stored field returns null + error with extensions.
                let r2 = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ operator(codename: \"Reed\", failNick: true) { id nickname } }"), &dispatcher, &ctx,
                ))).unwrap();
                assert_eq!(ctx.id_fetches.load(Ordering::Relaxed), 1);
                assert_eq!(r2["data"], serde_json::json!({ "operator": { "id": "op-7", "nickname": null } }));
                assert_eq!(r2["errors"][0]["path"], serde_json::json!(["operator", "nickname"]));
                assert_eq!(r2["errors"][0]["extensions"], serde_json::json!({ "code": "NO_NICK" }));

                // 3. Failed non-null stored field propagates null to nullable parent.
                let r3 = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ operator(codename: \"Reed\", failId: true) { id codename } }"), &dispatcher, &ctx,
                ))).unwrap();
                assert_eq!(r3["data"], serde_json::json!({ "operator": null }));
                assert_eq!(r3["errors"][0]["path"], serde_json::json!(["operator", "id"]));
                assert_eq!(r3["errors"][0]["extensions"], serde_json::json!({ "code": "NO_ID" }));

                // 4. Unselected read for selected non-null field errors without panicking.
                let r4 = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ operator(codename: \"Reed\", omitId: true) { id } }"), &dispatcher, &ctx,
                ))).unwrap();
                assert_eq!(r4["data"], serde_json::json!({ "operator": null }));
                assert_eq!(r4["errors"][0]["path"], serde_json::json!(["operator", "id"]));
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_consumer_handles_selection_argument_name_collisions_and_private_backing() {
        let schema = Schema::parse_and_validate(
            r#"
                type Operator { id: ID! }
                type Query { op(selection: String!, _selection: Int!): Operator }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        let consumer = r##"
            mod resolvers { pub struct Operator { pub id: necrassrs::Id } }
            use generated::fields;
            use necrassrs::{Field, Resolver, ResolverError};
            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}
            impl Resolver<fields::Query::op, ()> for Query {
                type Output = Option<resolvers::Operator>;
                async fn resolve(&self, _: &(), args: <fields::Query::op as Field>::Args) -> Result<Self::Output, ResolverError> {
                    let selected = args.selection().contains::<fields::Operator::id>();
                    Ok(Some(resolvers::Operator {
                        id: necrassrs::Id::from(format!("{}:{}:{selected}", args.selection, args.__selection)),
                    }))
                }
            }
            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let response = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ op(selection: \"a\", _selection: 3) { id } }"), &dispatcher, &(),
                ))).unwrap();
                assert_eq!(response, serde_json::json!({ "data": { "op": { "id": "a:3:true" } } }));
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);

        // Struct literal construction outside `generated` must fail because selection field is private.
        let literal_fail = r##"
            mod resolvers { pub struct Operator { pub id: necrassrs::Id } }
            fn bad() {
                let _ = generated::types::Query::op::Args {
                    selection: String::new(),
                    __selection: 0,
                    _selection: necrassrs::Selection::empty(),
                };
            }
        "##;
        assert_consumer_fails(
            &format!("mod generated {{ {generated} }}"),
            literal_fail,
            "E0451",
        );
    }

    #[test]
    fn generated_unreachable_non_root_object_and_concrete_abstract_enum_compile() {
        let schema = Schema::parse_and_validate(
            r#"
                interface Previewable { title: String! }
                type Draft implements Previewable { title: String! }
                type Query { ping: String! }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let generated = super::generate(&schema).unwrap();
        let consumer = r##"
            mod resolvers { #[allow(dead_code)] pub struct Draft { pub title: String } }
            use generated::{fields, types};
            use necrassrs::{Field, Resolver, ResolverError};
            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}
            impl Resolver<fields::Query::ping, ()> for Query {
                type Output = String;
                async fn resolve(&self, _: &(), _: <fields::Query::ping as Field>::Args) -> Result<Self::Output, ResolverError> {
                    let _ = types::Previewable::Draft(resolvers::Draft { title: String::from("x") });
                    Ok(String::from("pong"))
                }
            }
            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let response = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema, &necrassrs::Request::new("{ ping }"), &dispatcher, &(),
                ))).unwrap();
                assert_eq!(response, serde_json::json!({ "data": { "ping": "pong" } }));
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn generated_root_in_abstract_output_is_rejected_with_codegen_error() {
        for sdl in [
            "interface Node { id: ID! } type Query implements Node { id: ID! }",
            "union Any = Query type Query { id: ID! }",
        ] {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
            assert!(
                super::generate(&schema).is_err(),
                "expected CodegenError for {sdl}"
            );
        }
    }

    #[test]
    fn generated_relay_connection_opt_in_compiles_and_executes_without_node_clone() {
        let schema = Schema::parse_and_validate(
            r#"
                type PageInfo {
                    hasPreviousPage: Boolean!
                    hasNextPage: Boolean!
                    startCursor: String
                    endCursor: String
                }
                type User {
                    id: ID!
                    name: String!
                }
                type UserEdge {
                    cursor: String!
                    node: User!
                }
                type UserConnection {
                    edges: [UserEdge!]!
                    pageInfo: PageInfo!
                }
                type DbConnection {
                    host: String!
                }
                type Query {
                    users(first: Int, after: String, last: Int, before: String): UserConnection!
                    db: DbConnection!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let mut relay = crate::relay::RelayConfig::default();
        relay.connections.insert("UserConnection".to_owned());
        let generated = super::generate_with_relay(
            &schema,
            &crate::directives::DirectiveConfig::default(),
            &relay,
        )
        .unwrap();
        let consumer = r##"
            mod resolvers {
                // Deliberately does NOT implement Clone.
                pub struct User {
                    pub id: necrassrs::Id,
                    pub name: String,
                }
                pub struct DbConnection {
                    pub host: String,
                }
            }
            use generated::fields;
            use necrassrs::relay::{Connection, Edge, PaginationArgs};
            use necrassrs::{Field, Id, Resolver, ResolverError};
            struct Query;
            impl generated::resolvers::QueryResolver<()> for Query {}
            impl Resolver<fields::Query::users, ()> for Query {
                type Output = Connection<resolvers::User>;
                async fn resolve(
                    &self,
                    _: &(),
                    args: <fields::Query::users as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    let direction = PaginationArgs::new()
                        .first(args.first)
                        .after(args.after)
                        .last(args.last)
                        .before(args.before)
                        .validate()?
                        .into_direction()?;
                    let limit = direction.effective_limit(10, 50);
                    let all = vec![
                        Edge::new("c1", resolvers::User { id: Id::from("1"), name: String::from("Alice") }),
                        Edge::new("c2", resolvers::User { id: Id::from("2"), name: String::from("Bob") }),
                        Edge::new("c3", resolvers::User { id: Id::from("3"), name: String::from("Carol") }),
                    ];
                    Ok(Connection::from_keyset(&direction, all, limit))
                }
            }
            impl Resolver<fields::Query::db, ()> for Query {
                type Output = resolvers::DbConnection;
                async fn resolve(
                    &self,
                    _: &(),
                    _: <fields::Query::db as Field>::Args,
                ) -> Result<Self::Output, ResolverError> {
                    Ok(resolvers::DbConnection { host: String::from("localhost") })
                }
            }
            fn main() {
                let schema = necrassrs::Schema::parse_and_validate(generated::SDL, "schema.graphql").unwrap();
                let dispatcher = generated::dispatch::SchemaDispatcher::new(Query);
                let response = serde_json::to_value(futures::executor::block_on(necrassrs::execute(
                    &schema,
                    &necrassrs::Request::new(r#"{
                        users(first: 2) {
                            edges {
                                cursor
                                a: node { id name }
                                b: node { name }
                            }
                            pageInfo { hasPreviousPage hasNextPage startCursor endCursor }
                        }
                        db { host }
                    }"#),
                    &dispatcher,
                    &(),
                ))).unwrap();
                assert_eq!(response, serde_json::json!({
                    "data": {
                        "users": {
                            "edges": [
                                { "cursor": "c1", "a": { "id": "1", "name": "Alice" }, "b": { "name": "Alice" } },
                                { "cursor": "c2", "a": { "id": "2", "name": "Bob" }, "b": { "name": "Bob" } }
                            ],
                            "pageInfo": {
                                "hasPreviousPage": false,
                                "hasNextPage": true,
                                "startCursor": "c1",
                                "endCursor": "c2"
                            }
                        },
                        "db": { "host": "localhost" }
                    }
                }));
            }
        "##;
        assert_consumer(&format!("mod generated {{ {generated} }}"), consumer, true);
    }

    #[test]
    fn relay_connection_opt_in_rejects_extra_fields_and_invalid_shapes() {
        let cases = [
            // Extra field on Connection
            r#"
                type PageInfo { hasPreviousPage: Boolean! hasNextPage: Boolean! startCursor: String endCursor: String }
                type User { id: ID! }
                type UserEdge { cursor: String! node: User! }
                type UserConnection { edges: [UserEdge!]! pageInfo: PageInfo! totalCount: Int! }
                type Query { users: UserConnection! }
            "#,
            // Extra field on Edge
            r#"
                type PageInfo { hasPreviousPage: Boolean! hasNextPage: Boolean! startCursor: String endCursor: String }
                type User { id: ID! }
                type UserEdge { cursor: String! node: User! addedAt: String! }
                type UserConnection { edges: [UserEdge!]! pageInfo: PageInfo! }
                type Query { users: UserConnection! }
            "#,
            // Non-null startCursor on PageInfo
            r#"
                type PageInfo { hasPreviousPage: Boolean! hasNextPage: Boolean! startCursor: String! endCursor: String }
                type User { id: ID! }
                type UserEdge { cursor: String! node: User! }
                type UserConnection { edges: [UserEdge!]! pageInfo: PageInfo! }
                type Query { users: UserConnection! }
            "#,
            // Missing opted-in type
            r#"
                type Query { ping: String! }
            "#,
        ];

        let mut relay = crate::relay::RelayConfig::default();
        relay.connections.insert("UserConnection".to_owned());
        for sdl in cases {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
            assert!(
                super::generate_with_relay(
                    &schema,
                    &crate::directives::DirectiveConfig::default(),
                    &relay,
                )
                .is_err(),
                "expected CodegenError for {sdl}"
            );
        }
    }
}
