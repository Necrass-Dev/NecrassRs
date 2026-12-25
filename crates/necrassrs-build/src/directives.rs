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
}

pub(crate) fn directive_struct_name(sdl_name: &str) -> String {
    let mut chars = sdl_name.chars();
    let pascal = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    };
    rust_name(&pascal)
}

pub(crate) fn collect_runtime_directives(
    schema: &Valid<Schema>,
    config: &DirectiveConfig,
) -> Result<Vec<RuntimeDirective>, CodegenError> {
    let mut runtime_names = BTreeSet::new();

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
        match definition {
            ExtendedType::Scalar(scalar) => {
                check_unsupported_directives(
                    schema,
                    config,
                    scalar.directives.iter().map(|d| d.as_ref()),
                    "SCALAR",
                )?;
            }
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
            }
            ExtendedType::Union(union_) => {
                check_unsupported_directives(
                    schema,
                    config,
                    union_.directives.iter().map(|d| d.as_ref()),
                    "UNION",
                )?;
            }
            ExtendedType::Interface(interface) => {
                check_unsupported_directives(
                    schema,
                    config,
                    interface.directives.iter().map(|d| d.as_ref()),
                    "INTERFACE",
                )?;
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
            }
            ExtendedType::InputObject(input) => {
                check_unsupported_directives(
                    schema,
                    config,
                    input.directives.iter().map(|d| d.as_ref()),
                    "INPUT_OBJECT",
                )?;
                for field in input.fields.values() {
                    check_unsupported_directives(
                        schema,
                        config,
                        field.directives.iter().map(|d| d.as_ref()),
                        "INPUT_FIELD_DEFINITION",
                    )?;
                }
            }
            ExtendedType::Object(object) => {
                check_unsupported_directives(
                    schema,
                    config,
                    object.directives.iter().map(|d| d.as_ref()),
                    "OBJECT",
                )?;
                for field in object.fields.values() {
                    for arg in &field.arguments {
                        check_unsupported_directives(
                            schema,
                            config,
                            arg.directives.iter().map(|d| d.as_ref()),
                            "ARGUMENT_DEFINITION",
                        )?;
                    }
                    for directive in &field.directives {
                        let name = directive.name.as_str();
                        if !config.is_ignored(name) {
                            runtime_names.insert(name.to_owned());
                        }
                    }
                }
            }
        }
    }

    let mut seen_structs: BTreeMap<String, String> = BTreeMap::new();
    let mut result = Vec::with_capacity(runtime_names.len());
    for sdl_name in runtime_names {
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
        });
    }
    Ok(result)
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
