use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use reed_compiler::{
    Schema,
    ast::{Directive as AstDirective, DirectiveDefinition, Type, Value},
    schema::ExtendedType,
    validation::Valid,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::codegen::{CodegenError, boxed_input_fields, input_type, rust_name};

fn is_builtin_scalar_name(name: &str) -> bool {
    matches!(name, "String" | "Int" | "Float" | "Boolean" | "ID")
}

/// Build-time classification of non-runtime custom directives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectiveConfig {
    /// Custom directives kept in SDL/introspection that have no runtime effect.
    pub annotation_directives: BTreeSet<String>,
    /// Custom directives used only during code generation and stripped from `generated::SDL`.
    pub codegen_directives: BTreeSet<String>,
}

impl DirectiveConfig {
    pub(crate) fn validate(&self) -> Result<(), String> {
        for name in &self.annotation_directives {
            validate_configured_name(name, "annotation")?;
        }
        for name in &self.codegen_directives {
            validate_configured_name(name, "codegen-only")?;
            if self.annotation_directives.contains(name) {
                return Err(format!(
                    "Directive '{name}' cannot be configured as both annotation-only and codegen-only"
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn is_ignored(&self, name: &str) -> bool {
        is_builtin_directive(name)
            || self.annotation_directives.contains(name)
            || self.codegen_directives.contains(name)
    }
}

fn validate_configured_name(name: &str, kind: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("Empty {kind} directive name is not allowed"));
    }
    if name.starts_with('@') {
        return Err(format!(
            "Invalid {kind} directive name '{name}': omit the leading '@'"
        ));
    }
    if is_builtin_directive(name) {
        return Err(format!(
            "Built-in directive '{name}' cannot be configured as {kind}"
        ));
    }
    Ok(())
}

pub(crate) fn is_builtin_directive(name: &str) -> bool {
    matches!(
        name,
        "deprecated" | "specifiedBy" | "oneOf" | "skip" | "include"
    )
}

#[derive(Debug, Clone)]
pub(crate) struct RuntimeDirective {
    pub(crate) sdl_name: String,
    pub(crate) struct_name: String,
    pub(crate) is_field: bool,
    pub(crate) is_input: bool,
}

pub(crate) fn directive_struct_name(sdl_name: &str) -> String {
    let mut chars = sdl_name.chars();
    let pascal = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    };
    rust_name(&pascal)
}

fn record_runtime_directives<'a>(
    directives: impl IntoIterator<Item = &'a reed_compiler::ast::Directive>,
    config: &DirectiveConfig,
    runtime_roles: &mut BTreeMap<String, (bool, bool)>,
    is_input: bool,
) {
    for directive in directives {
        let name = directive.name.as_str();
        if !config.is_ignored(name) {
            let entry = runtime_roles.entry(name.to_owned()).or_default();
            if is_input {
                entry.1 = true;
            } else {
                entry.0 = true;
            }
        }
    }
}

fn collect_interface_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    interface: &reed_compiler::schema::InterfaceType,
    runtime_roles: &mut BTreeMap<String, (bool, bool)>,
) -> Result<(), CodegenError> {
    record_runtime_directives(
        interface.directives.iter().map(|d| d.as_ref()),
        config,
        runtime_roles,
        false,
    );
    for field in interface.fields.values() {
        check_unsupported_directives(
            schema,
            config,
            field.directives.iter().map(|d| d.as_ref()),
            "INTERFACE FIELD_DEFINITION",
        )?;
        for arg in &field.arguments {
            check_unsupported_directives(
                schema,
                config,
                arg.directives.iter().map(|d| d.as_ref()),
                "ARGUMENT_DEFINITION",
            )?;
        }
    }
    Ok(())
}

fn collect_object_directives(
    config: &DirectiveConfig,
    object: &reed_compiler::schema::ObjectType,
    runtime_roles: &mut BTreeMap<String, (bool, bool)>,
) {
    record_runtime_directives(
        object.directives.iter().map(|d| d.as_ref()),
        config,
        runtime_roles,
        false,
    );
    for field in object.fields.values() {
        for arg in &field.arguments {
            record_runtime_directives(
                arg.directives.iter().map(|d| d.as_ref()),
                config,
                runtime_roles,
                true,
            );
        }
        record_runtime_directives(
            field.directives.iter().map(|d| d.as_ref()),
            config,
            runtime_roles,
            false,
        );
    }
}

fn collect_type_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    definition: &ExtendedType,
    runtime_roles: &mut BTreeMap<String, (bool, bool)>,
) -> Result<(), CodegenError> {
    match definition {
        ExtendedType::Scalar(scalar) => check_unsupported_directives(
            schema,
            config,
            scalar.directives.iter().map(|d| d.as_ref()),
            "SCALAR",
        ),
        ExtendedType::Enum(enum_) => {
            check_unsupported_directives(
                schema,
                config,
                enum_.directives.iter().map(|d| d.as_ref()),
                "ENUM",
            )?;
            for value in enum_.values.values() {
                check_unsupported_directives(
                    schema,
                    config,
                    value.directives.iter().map(|d| d.as_ref()),
                    "ENUM_VALUE",
                )?;
            }
            Ok(())
        }
        ExtendedType::Union(union_) => check_unsupported_directives(
            schema,
            config,
            union_.directives.iter().map(|d| d.as_ref()),
            "UNION",
        ),
        ExtendedType::Interface(interface) => {
            collect_interface_directives(schema, config, interface, runtime_roles)
        }
        ExtendedType::InputObject(input) => {
            check_unsupported_directives(
                schema,
                config,
                input.directives.iter().map(|d| d.as_ref()),
                "INPUT_OBJECT",
            )?;
            for field in input.fields.values() {
                record_runtime_directives(
                    field.directives.iter().map(|d| d.as_ref()),
                    config,
                    runtime_roles,
                    true,
                );
            }
            Ok(())
        }
        ExtendedType::Object(object) => {
            collect_object_directives(config, object, runtime_roles);
            Ok(())
        }
    }
}

fn build_runtime_directive_list(
    schema: &Valid<Schema>,
    runtime_roles: BTreeMap<String, (bool, bool)>,
) -> Result<Vec<RuntimeDirective>, CodegenError> {
    let mut seen_structs: BTreeMap<String, String> = BTreeMap::new();
    let mut result = Vec::with_capacity(runtime_roles.len());
    for (sdl_name, (is_field, is_input)) in runtime_roles {
        let struct_name = directive_struct_name(&sdl_name);
        if let Some(prev) = seen_structs.insert(struct_name.clone(), sdl_name.clone()) {
            let location = schema
                .directive_definitions
                .get(sdl_name.as_str())
                .and_then(|d| d.location());
            return Err(CodegenError::new(
                format!(
                    "Directives '@{prev}' and '@{sdl_name}' map to the same Rust struct name '{struct_name}'"
                ),
                schema,
                location,
            ));
        }
        result.push(RuntimeDirective {
            sdl_name,
            struct_name,
            is_field,
            is_input,
        });
    }
    Ok(result)
}

pub(crate) fn collect_runtime_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
) -> Result<Vec<RuntimeDirective>, CodegenError> {
    let mut runtime_roles: BTreeMap<String, (bool, bool)> = BTreeMap::new();

    check_unsupported_directives(
        schema,
        config,
        schema
            .schema_definition
            .directives
            .iter()
            .map(|d| d.as_ref()),
        "SCHEMA",
    )?;

    for (type_name, definition) in &schema.types {
        if type_name.as_str().starts_with("__") {
            continue;
        }
        collect_type_directives(schema, config, definition, &mut runtime_roles)?;
    }

    build_runtime_directive_list(schema, runtime_roles)
}

fn check_unsupported_directives<'a>(
    schema: &Schema,
    config: &DirectiveConfig,
    directives: impl Iterator<Item = &'a AstDirective>,
    location_label: &str,
) -> Result<(), CodegenError> {
    for directive in directives {
        let name = directive.name.as_str();
        if !config.is_ignored(name) {
            return Err(CodegenError::new(
                format!(
                    "Unsupported custom directive '@{name}' on {location_label}. Configure it as an annotation-only or codegen-only directive if it has no runtime field middleware."
                ),
                schema,
                directive.name.location(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn generate_directives_module(
    schema: &Valid<Schema>,
    runtime_directives: &[RuntimeDirective],
) -> Result<TokenStream, CodegenError> {
    if runtime_directives.is_empty() {
        return Ok(quote! {});
    }

    let mut arg_structs = Vec::with_capacity(runtime_directives.len());
    let mut markers = Vec::with_capacity(runtime_directives.len());

    for directive in runtime_directives {
        let def = schema
            .directive_definitions
            .get(directive.sdl_name.as_str())
            .expect("validated directive definition must exist");
        let marker_ident = format_ident!("r#{}", rust_name(&directive.sdl_name));
        let sdl_name = &directive.sdl_name;

        let mut fields = Vec::with_capacity(def.arguments.len());
        for arg in &def.arguments {
            let arg_ident = format_ident!("r#{}", rust_name(arg.name.as_str()));
            let arg_ty = input_type(schema, arg.ty.as_ref(), &quote! { super::super::types })
                .ok_or_else(|| {
                    CodegenError::new(
                        format!(
                            "Unsupported directive argument type at @{sdl_name}({}): {}",
                            arg.name, arg.ty
                        ),
                        schema,
                        arg.ty.location(),
                    )
                })?;
            fields.push(quote! { pub #arg_ident: #arg_ty, });
        }

        arg_structs.push(quote! {
            pub struct #marker_ident {
                #(#fields)*
            }
        });

        markers.push(quote! {
            pub struct #marker_ident;

            impl ::necrassrs::Directive for #marker_ident {
                const NAME: &'static str = #sdl_name;
                type Args = self::args::#marker_ident;
            }
        });
    }

    Ok(quote! {
        #[allow(dead_code, non_snake_case, non_camel_case_types)]
        pub mod directives {
            pub mod args {
                #(#arg_structs)*
            }
            #(#markers)*
        }
    })
}

pub(crate) fn field_runtime_directives<'a>(
    directives: &'a [reed_compiler::Node<AstDirective>],
    config: &DirectiveConfig,
) -> Vec<&'a AstDirective> {
    directives
        .iter()
        .map(|d| d.as_ref())
        .filter(|d| !config.is_ignored(d.name.as_str()))
        .collect()
}

/// Collects effective field directives in outermost-to-innermost order:
/// implemented `INTERFACE` directives (for interfaces declaring `field_name`),
/// then `OBJECT` directives, then `FIELD_DEFINITION` directives.
pub(crate) fn effective_field_directives<'a>(
    schema: &'a Valid<Schema>,
    object: &'a reed_compiler::schema::ObjectType,
    field_name: &str,
    field: &'a reed_compiler::ast::FieldDefinition,
    config: &DirectiveConfig,
) -> Vec<&'a AstDirective> {
    let mut result = Vec::new();
    let mut visited = BTreeSet::new();
    let mut queue: std::collections::VecDeque<&str> = object
        .implements_interfaces
        .iter()
        .map(|name| name.as_str())
        .collect();
    while let Some(iface_name) = queue.pop_front() {
        if !visited.insert(iface_name) {
            continue;
        }
        let Some(ExtendedType::Interface(interface)) = schema.types.get(iface_name) else {
            continue;
        };
        if interface.fields.contains_key(field_name) {
            for directive in &interface.directives {
                if !config.is_ignored(directive.name.as_str()) {
                    result.push(directive.as_ref());
                }
            }
        }
        for parent in &interface.implements_interfaces {
            queue.push_back(parent.as_str());
        }
    }
    for directive in &object.directives {
        if !config.is_ignored(directive.name.as_str()) {
            result.push(directive.as_ref());
        }
    }
    for directive in &field.directives {
        if !config.is_ignored(directive.name.as_str()) {
            result.push(directive.as_ref());
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn wrap_field_with_directives(
    schema: &Valid<Schema>,
    applied: &[&AstDirective],
    field_type: &TokenStream,
    output_ty: &TokenStream,
    is_subscription: bool,
    inner_body: TokenStream,
    dirs_expr: TokenStream,
    context_ident: &TokenStream,
    types_path: &TokenStream,
) -> Result<(TokenStream, Vec<TokenStream>), CodegenError> {
    let mut bounds = Vec::with_capacity(applied.len());
    let mut arg_inits = Vec::with_capacity(applied.len());
    let boxed = boxed_input_fields(schema);

    for (index, directive) in applied.iter().enumerate() {
        let sdl_name = directive.name.as_str();
        let def = schema
            .directive_definitions
            .get(sdl_name)
            .expect("validated directive definition must exist");
        let marker_ident = format_ident!("r#{}", rust_name(sdl_name));
        let struct_ident = format_ident!("r#{}", directive_struct_name(sdl_name));
        let args_ty = quote! { super::directives::args::#marker_ident };
        let args_expr = const_directive_args(schema, def, directive, &args_ty, types_path, &boxed)?;
        let static_ident = format_ident!("DIRECTIVE_ARGS_{index}");
        let arg_var = format_ident!("__directive_args_{index}");
        arg_inits.push(quote! {
            static #static_ident: ::std::sync::OnceLock<::core::result::Result<#args_ty, ::std::string::String>> = ::std::sync::OnceLock::new();
            let #arg_var = #static_ident
                .get_or_init(|| -> ::core::result::Result<#args_ty, ::std::string::String> { Ok(#args_expr) })
                .as_ref()
                .map_err(|message| ::necrassrs::ResolverError::new(message.clone()))?;
        });

        let bound = if is_subscription {
            quote! {
                for<'stream> crate::resolvers::directives::#struct_ident:
                    ::necrassrs::FieldDirective<
                        super::directives::#marker_ident,
                        #field_type,
                        C,
                        ::necrassrs::SourceStream<'stream, #output_ty>,
                    >
            }
        } else {
            quote! {
                crate::resolvers::directives::#struct_ident:
                    ::necrassrs::FieldDirective<
                        super::directives::#marker_ident,
                        #field_type,
                        C,
                        #output_ty,
                    >
            }
        };
        bounds.push(bound);
    }

    let target_output = if is_subscription {
        quote! { ::necrassrs::SourceStream<'stream, #output_ty> }
    } else {
        quote! { #output_ty }
    };

    // Build from innermost (resolver) outward so applied[0] is outermost.
    let mut next_bindings = Vec::with_capacity(applied.len());
    let mut current_next = format_ident!("__directive_next_{}", applied.len());
    next_bindings.push(quote! {
        let #current_next = ::necrassrs::Next::new(move || async move {
            #inner_body
        });
    });

    for index in (1..applied.len()).rev() {
        let sdl_name = applied[index].name.as_str();
        let marker_ident = format_ident!("r#{}", rust_name(sdl_name));
        let struct_ident = format_ident!("r#{}", directive_struct_name(sdl_name));
        let arg_var = format_ident!("__directive_args_{index}");
        let inner_next = current_next;
        let outer_next = format_ident!("__directive_next_{index}");
        next_bindings.push(quote! {
            let #outer_next = ::necrassrs::Next::new(move || async move {
                <crate::resolvers::directives::#struct_ident as ::necrassrs::FieldDirective<
                    super::directives::#marker_ident,
                    #field_type,
                    C,
                    #target_output,
                >>::around(&__directives.#marker_ident, #context_ident, #arg_var, #inner_next).await
            });
        });
        current_next = outer_next;
    }

    let outer_sdl_name = applied[0].name.as_str();
    let outer_marker = format_ident!("r#{}", rust_name(outer_sdl_name));
    let outer_struct = format_ident!("r#{}", directive_struct_name(outer_sdl_name));
    let outer_arg = format_ident!("__directive_args_0");

    let wrapped = quote! {
        {
            let __directives = #dirs_expr;
            #(#arg_inits)*
            #(#next_bindings)*
            <crate::resolvers::directives::#outer_struct as ::necrassrs::FieldDirective<
                super::directives::#outer_marker,
                #field_type,
                C,
                #target_output,
            >>::around(&__directives.#outer_marker, #context_ident, #outer_arg, #current_next).await?
        }
    };

    Ok((wrapped, bounds))
}

fn const_directive_args(
    schema: &Schema,
    def: &DirectiveDefinition,
    applied: &AstDirective,
    args_ty: &TokenStream,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
) -> Result<TokenStream, CodegenError> {
    let mut field_inits = Vec::with_capacity(def.arguments.len());
    for arg_def in &def.arguments {
        let name = arg_def.name.as_str();
        let ident = format_ident!("r#{}", rust_name(name));
        let provided = applied
            .arguments
            .iter()
            .find(|a| a.name.as_str() == name)
            .map(|a| a.value.as_ref());
        let value_opt = provided.or(arg_def.default_value.as_deref());
        let expr = const_input_position(
            schema,
            arg_def.ty.as_ref(),
            value_opt,
            types_path,
            boxed,
            &format!("@{}.({name})", def.name),
        )?;
        field_inits.push(quote! { #ident: #expr, });
    }
    Ok(quote! { #args_ty { #(#field_inits)* } })
}

fn const_input_position(
    schema: &Schema,
    ty: &Type,
    value: Option<&Value>,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    coordinate: &str,
) -> Result<TokenStream, CodegenError> {
    match ty {
        Type::NonNullNamed(name) => {
            let val = value.ok_or_else(|| {
                CodegenError::new(
                    format!("Missing required directive argument at {coordinate}"),
                    schema,
                    None,
                )
            })?;
            const_named_value(schema, name.as_str(), val, types_path, boxed, coordinate)
        }
        Type::Named(name) => match value {
            None => Ok(quote! { ::necrassrs::GraphQLInput::Undefined }),
            Some(Value::Null) => Ok(quote! { ::necrassrs::GraphQLInput::Null }),
            Some(val) => {
                let inner =
                    const_named_value(schema, name.as_str(), val, types_path, boxed, coordinate)?;
                Ok(quote! { ::necrassrs::GraphQLInput::Value(#inner) })
            }
        },
        Type::NonNullList(item) => {
            let val = value.ok_or_else(|| {
                CodegenError::new(
                    format!("Missing required list directive argument at {coordinate}"),
                    schema,
                    None,
                )
            })?;
            const_list_value(schema, item, val, types_path, boxed, coordinate)
        }
        Type::List(item) => match value {
            None => Ok(quote! { ::necrassrs::GraphQLInput::Undefined }),
            Some(Value::Null) => Ok(quote! { ::necrassrs::GraphQLInput::Null }),
            Some(val) => {
                let inner = const_list_value(schema, item, val, types_path, boxed, coordinate)?;
                Ok(quote! { ::necrassrs::GraphQLInput::Value(#inner) })
            }
        },
    }
}

fn const_list_value(
    schema: &Schema,
    item_ty: &Type,
    value: &Value,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    coordinate: &str,
) -> Result<TokenStream, CodegenError> {
    let items = match value {
        Value::List(items) => items.iter().map(|v| v.as_ref()).collect::<Vec<_>>(),
        other => vec![other],
    };
    let mut exprs = Vec::with_capacity(items.len());
    for item in items {
        exprs.push(const_list_item(
            schema, item_ty, item, types_path, boxed, coordinate,
        )?);
    }
    Ok(quote! { ::std::vec![#(#exprs),*] })
}

fn const_list_item(
    schema: &Schema,
    ty: &Type,
    value: &Value,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    coordinate: &str,
) -> Result<TokenStream, CodegenError> {
    match ty {
        Type::NonNullNamed(name) => {
            const_named_value(schema, name.as_str(), value, types_path, boxed, coordinate)
        }
        Type::Named(name) => match value {
            Value::Null => Ok(quote! { ::core::option::Option::None }),
            other => {
                let inner =
                    const_named_value(schema, name.as_str(), other, types_path, boxed, coordinate)?;
                Ok(quote! { ::core::option::Option::Some(#inner) })
            }
        },
        Type::NonNullList(inner) => {
            const_list_value(schema, inner, value, types_path, boxed, coordinate)
        }
        Type::List(inner) => match value {
            Value::Null => Ok(quote! { ::core::option::Option::None }),
            other => {
                let inner = const_list_value(schema, inner, other, types_path, boxed, coordinate)?;
                Ok(quote! { ::core::option::Option::Some(#inner) })
            }
        },
    }
}

fn const_named_value(
    schema: &Schema,
    type_name: &str,
    value: &Value,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    coordinate: &str,
) -> Result<TokenStream, CodegenError> {
    if is_builtin_scalar_name(type_name) {
        return match (type_name, value) {
            ("String", Value::String(s)) => {
                let s = s.as_str();
                Ok(quote! { ::std::string::String::from(#s) })
            }
            ("Int", Value::Int(i)) => {
                let parsed: i32 = i.try_to_i32().map_err(|_| {
                    CodegenError::new(
                        format!("Invalid Int directive argument at {coordinate}"),
                        schema,
                        None,
                    )
                })?;
                Ok(quote! { #parsed })
            }
            ("Float", Value::Float(f)) => {
                let parsed: f64 = f.try_to_f64().map_err(|_| {
                    CodegenError::new(
                        format!("Invalid Float directive argument at {coordinate}"),
                        schema,
                        None,
                    )
                })?;
                Ok(quote! { #parsed })
            }
            ("Float", Value::Int(i)) => {
                let parsed: f64 = i.try_to_f64().map_err(|_| {
                    CodegenError::new(
                        format!("Invalid Float directive argument at {coordinate}"),
                        schema,
                        None,
                    )
                })?;
                Ok(quote! { #parsed })
            }
            ("Boolean", Value::Boolean(b)) => Ok(quote! { #b }),
            ("ID", Value::String(s)) => {
                let s = s.as_str();
                Ok(quote! { ::necrassrs::Id::from(#s) })
            }
            ("ID", Value::Int(i)) => {
                let s = i.as_str();
                Ok(quote! { ::necrassrs::Id::from(#s) })
            }
            _ => Err(CodegenError::new(
                format!("Invalid {type_name} directive argument at {coordinate}"),
                schema,
                None,
            )),
        };
    }

    match schema.types.get(type_name) {
        Some(ExtendedType::Enum(_)) => match value {
            Value::Enum(variant) => {
                let enum_ident = format_ident!("r#{}", rust_name(type_name));
                let var_ident = format_ident!("r#{}", rust_name(variant.as_str()));
                Ok(quote! { #types_path::#enum_ident::#var_ident })
            }
            _ => Err(CodegenError::new(
                format!("Expected Enum {type_name} directive argument at {coordinate}"),
                schema,
                None,
            )),
        },
        Some(ExtendedType::Scalar(_)) => {
            let scalar_ident = format_ident!("r#{}", rust_name(type_name));
            let lit = const_scalar_literal(value);
            Ok(quote! {
                <crate::resolvers::#scalar_ident as ::necrassrs::Scalar>::parse_literal(&#lit)
                    .map_err(|error| error.to_string())?
            })
        }
        Some(ExtendedType::InputObject(input)) => match value {
            Value::Object(entries) => {
                let input_ident = format_ident!("r#{}", rust_name(type_name));
                if input.directives.has("oneOf") {
                    let (field_name, field_val) = entries.first().ok_or_else(|| {
                        CodegenError::new(
                            format!(
                                "Expected one field for @oneOf input {type_name} at {coordinate}"
                            ),
                            schema,
                            None,
                        )
                    })?;
                    let field_def = input.fields.get(field_name.as_str()).ok_or_else(|| {
                        CodegenError::new(
                            format!("Unknown field {field_name} on {type_name} at {coordinate}"),
                            schema,
                            None,
                        )
                    })?;
                    let var_ident = format_ident!("r#{}", rust_name(field_name.as_str()));
                    let inner = const_named_value(
                        schema,
                        field_def.ty.inner_named_type().as_str(),
                        field_val.as_ref(),
                        types_path,
                        boxed,
                        coordinate,
                    )?;
                    let is_boxed = boxed
                        .iter()
                        .any(|(t, f)| t.as_str() == type_name && f.as_str() == field_name.as_str());
                    let inner = if is_boxed {
                        quote! { ::std::boxed::Box::new(#inner) }
                    } else {
                        inner
                    };
                    return Ok(quote! { #types_path::#input_ident::#var_ident(#inner) });
                }

                let mut field_inits = Vec::with_capacity(input.fields.len());
                for (field_name, field_def) in &input.fields {
                    let field_ident = format_ident!("r#{}", rust_name(field_name.as_str()));
                    let provided = entries
                        .iter()
                        .find(|(n, _)| n.as_str() == field_name.as_str())
                        .map(|(_, v)| v.as_ref());
                    let val_opt = provided.or(field_def.default_value.as_deref());
                    let mut expr = const_input_position(
                        schema,
                        field_def.ty.as_ref(),
                        val_opt,
                        types_path,
                        boxed,
                        coordinate,
                    )?;
                    if boxed
                        .iter()
                        .any(|(t, f)| t.as_str() == type_name && f.as_str() == field_name.as_str())
                    {
                        expr = quote! { ::std::boxed::Box::new(#expr) };
                    }
                    field_inits.push(quote! { #field_ident: #expr, });
                }
                Ok(quote! { #types_path::#input_ident { #(#field_inits)* } })
            }
            _ => Err(CodegenError::new(
                format!("Expected InputObject {type_name} directive argument at {coordinate}"),
                schema,
                None,
            )),
        },
        _ => Err(CodegenError::new(
            format!("Unsupported directive argument type {type_name} at {coordinate}"),
            schema,
            None,
        )),
    }
}

fn const_scalar_literal(value: &Value) -> TokenStream {
    match value {
        Value::Null => quote! { ::necrassrs::ScalarLiteral::Null },
        Value::Boolean(b) => quote! { ::necrassrs::ScalarLiteral::Boolean(#b) },
        Value::String(s) => {
            let s = s.as_str();
            quote! { ::necrassrs::ScalarLiteral::String(::std::string::String::from(#s).into()) }
        }
        Value::Int(i) => {
            let s = i.as_str();
            quote! { ::necrassrs::ScalarLiteral::Int(::reed_compiler::ast::IntValue::new_parsed(#s)) }
        }
        Value::Float(f) => {
            let s = f.as_str();
            quote! { ::necrassrs::ScalarLiteral::Float(::reed_compiler::ast::FloatValue::new_parsed(#s)) }
        }
        Value::Enum(e) => {
            let s = e.as_str();
            quote! { ::necrassrs::ScalarLiteral::Enum(::reed_compiler::Name::new_unchecked(#s)) }
        }
        Value::List(items) => {
            let elems = items.iter().map(|i| {
                let lit = const_scalar_literal(i.as_ref());
                quote! { ::reed_compiler::Node::new(#lit) }
            });
            quote! { ::necrassrs::ScalarLiteral::List(::std::vec![#(#elems),*]) }
        }
        Value::Object(entries) => {
            let pairs = entries.iter().map(|(k, v)| {
                let k = k.as_str();
                let lit = const_scalar_literal(v.as_ref());
                quote! { (::reed_compiler::Name::new_unchecked(#k), ::reed_compiler::Node::new(#lit)) }
            });
            quote! { ::necrassrs::ScalarLiteral::Object(::std::vec![#(#pairs),*]) }
        }
        Value::Variable(_) => quote! { ::necrassrs::ScalarLiteral::Null },
    }
}

pub(crate) fn input_objects_with_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for (name, def) in &schema.types {
        let ExtendedType::InputObject(input) = def else {
            continue;
        };
        if input
            .fields
            .values()
            .any(|f| !field_runtime_directives(&f.directives, config).is_empty())
        {
            set.insert(name.as_str().to_owned());
        }
    }
    loop {
        let mut changed = false;
        for (name, def) in &schema.types {
            if set.contains(name.as_str()) {
                continue;
            }
            let ExtendedType::InputObject(input) = def else {
                continue;
            };
            if input
                .fields
                .values()
                .any(|f| set.contains(f.ty.inner_named_type().as_str()))
            {
                set.insert(name.as_str().to_owned());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    set
}

fn input_helper_ident(type_name: &str) -> proc_macro2::Ident {
    format_ident!("__apply_input_{}", rust_name(type_name))
}

#[allow(clippy::too_many_arguments)]
fn emit_apply_input_directives(
    schema: &Valid<Schema>,
    applied: &[&AstDirective],
    value_ty: &TokenStream,
    value_expr: &TokenStream,
    dirs_expr: &TokenStream,
    context_expr: &TokenStream,
    path_expr: &TokenStream,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    let mut stmts = Vec::with_capacity(applied.len());
    for (index, directive) in applied.iter().enumerate() {
        let sdl_name = directive.name.as_str();
        let def = schema
            .directive_definitions
            .get(sdl_name)
            .expect("validated directive definition must exist");
        let marker_ident = format_ident!("r#{}", rust_name(sdl_name));
        let struct_ident = format_ident!("r#{}", directive_struct_name(sdl_name));
        let args_ty = quote! { super::directives::args::#marker_ident };
        let args_expr = const_directive_args(schema, def, directive, &args_ty, types_path, boxed)?;
        let static_ident = format_ident!("INPUT_DIRECTIVE_ARGS_{index}");
        bounds.push(quote! {
            crate::resolvers::directives::#struct_ident:
                ::necrassrs::InputDirective<super::directives::#marker_ident, #value_ty, C>
        });
        stmts.push(quote! {
            {
                static #static_ident: ::std::sync::OnceLock<::core::result::Result<#args_ty, ::std::string::String>> = ::std::sync::OnceLock::new();
                let __d_args = #static_ident
                    .get_or_init(|| -> ::core::result::Result<#args_ty, ::std::string::String> { Ok(#args_expr) })
                    .as_ref()
                    .map_err(|message| ::necrassrs::ResolverError::new(message.clone()))?;
                <crate::resolvers::directives::#struct_ident as ::necrassrs::InputDirective<
                    super::directives::#marker_ident,
                    #value_ty,
                    C,
                >>::apply(&(#dirs_expr).#marker_ident, #context_expr, __d_args, #value_expr)
                .await
                .map_err(|err| {
                    if err.extensions().is_some_and(|e| e.contains_key("inputPath")) {
                        err
                    } else {
                        err.with_extension("inputPath", ::necrassrs::JsonValue::Array((#path_expr).clone()))
                    }
                })?;
            }
        });
    }
    Ok(quote! { #(#stmts)* })
}

fn emit_recurse_input_type(
    ty: &Type,
    is_top_level: bool,
    value_expr: &TokenStream,
    dirs_expr: &TokenStream,
    context_expr: &TokenStream,
    path_expr: &TokenStream,
    input_objs: &BTreeSet<String>,
) -> TokenStream {
    if !input_objs.contains(ty.inner_named_type().as_str()) {
        return quote! {};
    }
    match ty {
        Type::NonNullNamed(name) => {
            let helper = input_helper_ident(name.as_str());
            quote! {
                #helper(#value_expr, #context_expr, #dirs_expr, #path_expr).await?;
            }
        }
        Type::Named(name) => {
            let helper = input_helper_ident(name.as_str());
            if is_top_level {
                quote! {
                    if let ::necrassrs::GraphQLInput::Value(__inner) = #value_expr {
                        #helper(__inner, #context_expr, #dirs_expr, #path_expr).await?;
                    }
                }
            } else {
                quote! {
                    if let ::core::option::Option::Some(__inner) = #value_expr {
                        #helper(__inner, #context_expr, #dirs_expr, #path_expr).await?;
                    }
                }
            }
        }
        Type::NonNullList(item) => {
            let inner = emit_recurse_input_type(
                item,
                false,
                &quote! { __item },
                dirs_expr,
                context_expr,
                path_expr,
                input_objs,
            );
            quote! {
                for (__idx, __item) in (#value_expr).iter_mut().enumerate() {
                    (#path_expr).push(::necrassrs::JsonValue::from(__idx as i64));
                    #inner
                    (#path_expr).pop();
                }
            }
        }
        Type::List(item) => {
            let inner = emit_recurse_input_type(
                item,
                false,
                &quote! { __item },
                dirs_expr,
                context_expr,
                path_expr,
                input_objs,
            );
            if is_top_level {
                quote! {
                    if let ::necrassrs::GraphQLInput::Value(__list) = #value_expr {
                        for (__idx, __item) in __list.iter_mut().enumerate() {
                            (#path_expr).push(::necrassrs::JsonValue::from(__idx as i64));
                            #inner
                            (#path_expr).pop();
                        }
                    }
                }
            } else {
                quote! {
                    if let ::core::option::Option::Some(__list) = #value_expr {
                        for (__idx, __item) in __list.iter_mut().enumerate() {
                            (#path_expr).push(::necrassrs::JsonValue::from(__idx as i64));
                            #inner
                            (#path_expr).pop();
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_input_field_directive_stmts(
    schema: &Valid<Schema>,
    type_name: &str,
    graphql_field: &str,
    applied: &[&reed_compiler::ast::Directive],
    ty: &Type,
    val_expr: &TokenStream,
    types_path: &TokenStream,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    all_bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    if applied.is_empty() {
        return Ok(quote! {});
    }
    let field_ty = input_type(schema, ty, types_path).ok_or_else(|| {
        CodegenError::new(
            format!("Unsupported input field type at {type_name}.{graphql_field}"),
            schema,
            ty.inner_named_type().location(),
        )
    })?;
    emit_apply_input_directives(
        schema,
        applied,
        &field_ty,
        val_expr,
        &quote! { __directives },
        &quote! { __context },
        &quote! { __path },
        types_path,
        boxed,
        all_bounds,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_one_of_input_helper_body(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    type_name: &str,
    type_ident: &proc_macro2::Ident,
    input: &reed_compiler::schema::InputObjectType,
    input_objs: &BTreeSet<String>,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    types_path: &TokenStream,
    all_bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    let mut arms = Vec::with_capacity(input.fields.len());
    for (field_name, field_def) in &input.fields {
        let graphql_field = field_name.as_str();
        let var_ident = format_ident!("r#{}", rust_name(graphql_field));
        let applied = field_runtime_directives(&field_def.directives, config);
        let is_boxed = boxed
            .iter()
            .any(|(t, f)| t.as_str() == type_name && f.as_str() == graphql_field);
        let val_expr = if is_boxed {
            quote! { &mut **__inner }
        } else {
            quote! { __inner }
        };
        let non_null_ty = Type::NonNullNamed(field_def.ty.inner_named_type().clone());
        let dir_stmts = emit_input_field_directive_stmts(
            schema,
            type_name,
            graphql_field,
            &applied,
            &non_null_ty,
            &val_expr,
            types_path,
            boxed,
            all_bounds,
        )?;
        let recurse = emit_recurse_input_type(
            &non_null_ty,
            false,
            &val_expr,
            &quote! { __directives },
            &quote! { __context },
            &quote! { __path },
            input_objs,
        );
        arms.push(quote! {
            super::types::#type_ident::#var_ident(__inner) => {
                __path.push(::necrassrs::JsonValue::from(#graphql_field));
                #dir_stmts
                #recurse
                __path.pop();
            }
        });
    }
    Ok(quote! { match __value { #(#arms)* } })
}

#[allow(clippy::too_many_arguments)]
fn generate_standard_input_helper_body(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    type_name: &str,
    input: &reed_compiler::schema::InputObjectType,
    input_objs: &BTreeSet<String>,
    boxed: &HashSet<(reed_compiler::Name, reed_compiler::Name)>,
    types_path: &TokenStream,
    all_bounds: &mut Vec<TokenStream>,
) -> Result<TokenStream, CodegenError> {
    let mut field_stmts = Vec::new();
    for (field_name, field_def) in &input.fields {
        let graphql_field = field_name.as_str();
        let field_ident = format_ident!("r#{}", rust_name(graphql_field));
        let applied = field_runtime_directives(&field_def.directives, config);
        let needs_recurse = input_objs.contains(field_def.ty.inner_named_type().as_str());
        if applied.is_empty() && !needs_recurse {
            continue;
        }
        let is_boxed = boxed
            .iter()
            .any(|(t, f)| t.as_str() == type_name && f.as_str() == graphql_field);
        let val_expr = if is_boxed {
            quote! { &mut *__value.#field_ident }
        } else {
            quote! { &mut __value.#field_ident }
        };
        let dir_stmts = emit_input_field_directive_stmts(
            schema,
            type_name,
            graphql_field,
            &applied,
            field_def.ty.as_ref(),
            &val_expr,
            types_path,
            boxed,
            all_bounds,
        )?;
        let recurse = if is_boxed {
            emit_recurse_boxed_input_type(
                field_def.ty.as_ref(),
                &quote! { &mut __value.#field_ident },
                &quote! { __directives },
                &quote! { __context },
                &quote! { __path },
                input_objs,
            )
        } else {
            emit_recurse_input_type(
                field_def.ty.as_ref(),
                true,
                &val_expr,
                &quote! { __directives },
                &quote! { __context },
                &quote! { __path },
                input_objs,
            )
        };
        field_stmts.push(quote! {
            __path.push(::necrassrs::JsonValue::from(#graphql_field));
            #dir_stmts
            #recurse
            __path.pop();
        });
    }
    Ok(quote! { #(#field_stmts)* })
}

pub(crate) fn generate_input_directive_helpers(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    input_objs: &BTreeSet<String>,
) -> Result<(TokenStream, Vec<TokenStream>), CodegenError> {
    if input_objs.is_empty() {
        return Ok((quote! {}, Vec::new()));
    }
    let boxed = boxed_input_fields(schema);
    let types_path = quote! { super::types };
    let mut all_bounds = Vec::new();
    let mut helper_bodies = Vec::with_capacity(input_objs.len());

    for type_name in input_objs {
        let Some(ExtendedType::InputObject(input)) = schema.types.get(type_name.as_str()) else {
            continue;
        };
        let type_ident = format_ident!("r#{}", rust_name(type_name));
        let helper_name = input_helper_ident(type_name);
        let is_one_of = input.directives.has("oneOf");

        let body = if is_one_of {
            generate_one_of_input_helper_body(
                schema,
                config,
                type_name,
                &type_ident,
                input,
                input_objs,
                &boxed,
                &types_path,
                &mut all_bounds,
            )?
        } else {
            generate_standard_input_helper_body(
                schema,
                config,
                type_name,
                input,
                input_objs,
                &boxed,
                &types_path,
                &mut all_bounds,
            )?
        };

        helper_bodies.push((helper_name, type_ident, body));
    }

    let funcs = helper_bodies
        .into_iter()
        .map(|(helper_name, type_ident, body)| {
            quote! {
                #[allow(dead_code, non_snake_case)]
                fn #helper_name<'a, C: ::core::marker::Sync>(
                    __value: &'a mut super::types::#type_ident,
                    __context: &'a C,
                    __directives: &'a Directives,
                    __path: &'a mut ::std::vec::Vec<::necrassrs::JsonValue>,
                ) -> ::core::pin::Pin<
                    ::std::boxed::Box<
                        dyn ::core::future::Future<
                            Output = ::core::result::Result<(), ::necrassrs::ResolverError>,
                        > + ::core::marker::Send
                            + 'a,
                    >,
                >
                where
                    #(#all_bounds,)*
                {
                    ::std::boxed::Box::pin(async move {
                        #body
                        Ok(())
                    })
                }
            }
        });

    Ok((quote! { #(#funcs)* }, all_bounds))
}

fn emit_recurse_boxed_input_type(
    ty: &Type,
    value_expr: &TokenStream,
    dirs_expr: &TokenStream,
    context_expr: &TokenStream,
    path_expr: &TokenStream,
    input_objs: &BTreeSet<String>,
) -> TokenStream {
    if !input_objs.contains(ty.inner_named_type().as_str()) {
        return quote! {};
    }
    match ty {
        Type::NonNullNamed(name) => {
            let helper = input_helper_ident(name.as_str());
            quote! {
                #helper(&mut **(#value_expr), #context_expr, #dirs_expr, #path_expr).await?;
            }
        }
        Type::Named(name) => {
            let helper = input_helper_ident(name.as_str());
            quote! {
                if let ::necrassrs::GraphQLInput::Value(__inner) = #value_expr {
                    #helper(&mut **__inner, #context_expr, #dirs_expr, #path_expr).await?;
                }
            }
        }
        _ => emit_recurse_input_type(
            ty,
            true,
            value_expr,
            dirs_expr,
            context_expr,
            path_expr,
            input_objs,
        ),
    }
}

pub(crate) fn generate_field_input_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
    field: &reed_compiler::ast::FieldDefinition,
    args_var: &TokenStream,
    dirs_expr: &TokenStream,
    context_expr: &TokenStream,
    input_objs: &BTreeSet<String>,
) -> Result<(TokenStream, Vec<TokenStream>), CodegenError> {
    let boxed = boxed_input_fields(schema);
    let types_path = quote! { super::types };
    let mut bounds = Vec::new();
    let mut arg_stmts = Vec::new();

    for arg in &field.arguments {
        let graphql_arg = arg.name.as_str();
        let arg_ident = format_ident!("r#{}", rust_name(graphql_arg));
        let applied = field_runtime_directives(&arg.directives, config);
        let needs_recurse = input_objs.contains(arg.ty.inner_named_type().as_str());
        if applied.is_empty() && !needs_recurse {
            continue;
        }
        let val_expr = quote! { &mut #args_var.#arg_ident };
        let dir_stmts = if applied.is_empty() {
            quote! {}
        } else {
            let arg_ty = input_type(schema, arg.ty.as_ref(), &types_path).ok_or_else(|| {
                CodegenError::new(
                    format!("Unsupported argument type at ({graphql_arg})"),
                    schema,
                    arg.ty.location(),
                )
            })?;
            emit_apply_input_directives(
                schema,
                &applied,
                &arg_ty,
                &val_expr,
                dirs_expr,
                context_expr,
                &quote! { &mut __input_path },
                &types_path,
                &boxed,
                &mut bounds,
            )?
        };
        let recurse = emit_recurse_input_type(
            arg.ty.as_ref(),
            true,
            &val_expr,
            dirs_expr,
            context_expr,
            &quote! { &mut __input_path },
            input_objs,
        );
        arg_stmts.push(quote! {
            __input_path.push(::necrassrs::JsonValue::from(#graphql_arg));
            #dir_stmts
            #recurse
            __input_path.pop();
        });
    }

    if arg_stmts.is_empty() {
        return Ok((quote! {}, bounds));
    }
    Ok((
        quote! {
            {
                let mut __input_path: ::std::vec::Vec<::necrassrs::JsonValue> = ::std::vec::Vec::new();
                #(#arg_stmts)*
            }
        },
        bounds,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reed_compiler::Schema;

    fn parse(sdl: &str) -> Valid<Schema> {
        Schema::parse_and_validate(sdl, "schema.graphql").expect("valid test SDL")
    }

    #[test]
    fn directive_config_validate_rejects_invalid_builtin_and_overlapping_names() {
        let mut valid = DirectiveConfig::default();
        valid.annotation_directives.insert("tag".into());
        valid.codegen_directives.insert("batch".into());
        assert!(valid.validate().is_ok());

        for bad in ["", "@tag"] {
            let mut cfg = DirectiveConfig::default();
            cfg.annotation_directives.insert(bad.into());
            assert!(cfg.validate().is_err(), "expected error for '{bad}'");
        }

        for builtin in ["deprecated", "specifiedBy", "oneOf", "skip", "include"] {
            let mut cfg = DirectiveConfig::default();
            cfg.codegen_directives.insert(builtin.into());
            assert!(
                cfg.validate().is_err(),
                "expected error for builtin '{builtin}'"
            );
        }

        let mut overlap = DirectiveConfig::default();
        overlap.annotation_directives.insert("dup".into());
        overlap.codegen_directives.insert("dup".into());
        assert!(overlap.validate().unwrap_err().contains("both"));
    }

    #[test]
    fn directive_struct_name_handles_case_underscores_and_collisions() {
        assert_eq!(directive_struct_name("hasRole"), "HasRole");
        assert_eq!(directive_struct_name("rate_limit"), "Rate_limit");
        assert_eq!(directive_struct_name(""), "");

        let schema = parse(
            r#"
            directive @foo on FIELD_DEFINITION
            directive @Foo on FIELD_DEFINITION
            type Query {
                a: String! @foo
                b: String! @Foo
            }
            "#,
        );
        let err = collect_runtime_directives(&schema, &DirectiveConfig::default()).unwrap_err();
        assert!(err.to_string().contains("same Rust struct name"));
    }

    #[test]
    fn unsupported_directive_locations_fail_unless_configured_as_ignored() {
        let cases = [
            (
                "SCHEMA",
                "directive @d on SCHEMA schema @d { query: Query } type Query { a: String! }",
            ),
            (
                "SCALAR",
                "directive @d on SCALAR scalar Custom @d type Query { a: Custom! }",
            ),
            (
                "ENUM",
                "directive @d on ENUM enum E @d { A } type Query { a: E! }",
            ),
            (
                "ENUM_VALUE",
                "directive @d on ENUM_VALUE enum E { A @d } type Query { a: E! }",
            ),
            (
                "UNION",
                "directive @d on UNION type A { x: Int! } union U @d = A type Query { a: U! }",
            ),
            (
                "INPUT_OBJECT",
                "directive @d on INPUT_OBJECT input I @d { x: Int! } type Query { a(i: I!): Int! }",
            ),
            (
                "INTERFACE FIELD_DEFINITION",
                "directive @d on FIELD_DEFINITION interface N { id: ID! @d } type A implements N { id: ID! } type Query { a: A! }",
            ),
            (
                "ARGUMENT_DEFINITION",
                "directive @d on ARGUMENT_DEFINITION interface N { f(x: Int! @d): Int! } type A implements N { f(x: Int!): Int! } type Query { a: A! }",
            ),
        ];

        let mut ignored = DirectiveConfig::default();
        ignored.annotation_directives.insert("d".into());

        for (expected_loc, sdl) in cases {
            let schema = parse(sdl);
            let err = collect_runtime_directives(&schema, &DirectiveConfig::default()).unwrap_err();
            assert!(
                err.to_string().contains(expected_loc),
                "expected '{expected_loc}' in error: {err}"
            );
            let ok = collect_runtime_directives(&schema, &ignored).unwrap();
            assert!(ok.is_empty());
        }
    }

    #[test]
    fn const_directive_args_generates_all_literal_and_input_kinds() {
        let schema = parse(
            r#"
            scalar Json
            enum Role { USER ADMIN }
            input Leaf { tag: String!, opt: Int, def: Int = 7 }
            input OneOfArg @oneOf { text: String, num: Int }
            input Nested {
                leaf: Leaf!,
                optLeaf: Leaf,
                items: [Int!]!,
                optItems: [Int],
                matrix: [[String!]],
                next: Nested
            }
            directive @everything(
                i: Int!,
                f: Float!,
                fFromInt: Float!,
                s: String!,
                b: Boolean!,
                idStr: ID!,
                idInt: ID!,
                role: Role!,
                optRole: Role,
                omitted: String,
                explicitNull: String,
                withDefault: Int = 42,
                singleToList: [Int!]!,
                nullList: [Int],
                customStr: Json!,
                customInt: Json!,
                customFloat: Json!,
                customBool: Json!,
                customList: Json!,
                customObj: Json!,
                customNull: Json,
                nested: Nested!,
                choice: OneOfArg!
            ) on FIELD_DEFINITION
            type Query {
                hello: String! @everything(
                    i: 1,
                    f: 1.5,
                    fFromInt: 2,
                    s: "hi",
                    b: true,
                    idStr: "abc",
                    idInt: 99,
                    role: ADMIN,
                    optRole: USER,
                    explicitNull: null,
                    singleToList: 5,
                    nullList: null,
                    customStr: "x",
                    customInt: 10,
                    customFloat: 2.5,
                    customBool: false,
                    customList: [1, "two", true],
                    customObj: { k: "v", n: 3 },
                    customNull: null,
                    nested: {
                        leaf: { tag: "t", opt: null },
                        optLeaf: { tag: "o" },
                        items: [1, 2],
                        optItems: [1, null],
                        matrix: [["a"], null],
                        next: null
                    },
                    choice: { text: "picked" }
                )
            }
            "#,
        );
        let config = DirectiveConfig::default();
        let runtime = collect_runtime_directives(&schema, &config).unwrap();
        let module_tokens = generate_directives_module(&schema, &runtime)
            .unwrap()
            .to_string();
        assert!(module_tokens.contains("pub struct r#everything"));
        assert!(module_tokens.contains("Args"));

        let query = schema.get_object("Query").unwrap();
        let field = query.fields.get("hello").unwrap();
        let applied = effective_field_directives(&schema, query, "hello", field, &config);
        assert_eq!(applied.len(), 1);
        let (wrapped, bounds) = wrap_field_with_directives(
            &schema,
            &applied,
            &quote! { super::fields::Query::hello },
            &quote! { String },
            false,
            quote! { Ok(String::new()) },
            quote! { &self.directives },
            &quote! { context },
            &quote! { super::types },
        )
        .unwrap();
        let code = wrapped.to_string();
        assert!(code.contains("GraphQLInput :: Undefined"));
        assert!(code.contains("GraphQLInput :: Null"));
        assert!(code.contains("ScalarLiteral :: Object"));
        assert!(code.contains("ScalarLiteral :: List"));
        assert!(code.contains("OneOfArg :: r#text"));
        assert_eq!(bounds.len(), 1);
    }

    #[test]
    fn input_directive_helpers_cover_nested_lists_recursive_boxed_and_one_of() {
        let schema = parse(
            r#"
            directive @trim on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
            input Tree {
                label: String! @trim,
                child: Tree,
                children: [Tree!],
                optChildren: [Tree]
            }
            input Choice @oneOf {
                name: String @trim,
                tree: Tree
            }
            type Query {
                run(
                    direct: String @trim,
                    tree: Tree!,
                    optTree: Tree,
                    listTrees: [Tree!]!,
                    optListTrees: [Tree],
                    choice: Choice!
                ): String!
            }
            "#,
        );
        let config = DirectiveConfig::default();
        let objs = input_objects_with_directives(&schema, &config);
        assert!(objs.contains("Tree"));
        assert!(objs.contains("Choice"));

        let (helpers, helper_bounds) =
            generate_input_directive_helpers(&schema, &config, &objs).unwrap();
        let helpers_code = helpers.to_string();
        assert!(helpers_code.contains("__apply_input_Tree"));
        assert!(helpers_code.contains("__apply_input_Choice"));
        assert!(!helper_bounds.is_empty());

        let query = schema.get_object("Query").unwrap();
        let field = query.fields.get("run").unwrap();
        let (field_stmts, field_bounds) = generate_field_input_directives(
            &schema,
            &config,
            field,
            &quote! { args },
            &quote! { &self.directives },
            &quote! { context },
            &objs,
        )
        .unwrap();
        let field_code = field_stmts.to_string();
        assert!(field_code.contains("__apply_input_Tree"));
        assert!(field_code.contains("__apply_input_Choice"));
        assert!(!field_bounds.is_empty());
    }
}
