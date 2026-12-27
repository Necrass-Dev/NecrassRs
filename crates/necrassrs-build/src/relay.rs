use std::collections::{BTreeMap, BTreeSet};

use reed_compiler::{Schema, ast::Type, schema::ExtendedType, validation::Valid};

use crate::codegen::CodegenError;

/// Opt-in configuration for Relay Cursor Connections result mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayConfig {
    /// GraphQL `*Connection` object type names mapped to `necrassrs::relay::Connection<Node>`.
    pub connections: BTreeSet<String>,
}

impl RelayConfig {
    /// Returns `true` when no Relay connections are opted in.
    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
    }

    /// Validates builder-supplied connection names before schema loading.
    pub fn validate(&self) -> Result<(), String> {
        for name in &self.connections {
            if name.trim().is_empty() {
                return Err("Relay connection type name must not be empty".to_owned());
            }
        }
        Ok(())
    }
}

/// Validated Relay connection mapping metadata.
#[derive(Debug, Clone)]
pub(crate) struct RelayConnectionSpec {
    pub edge_type: String,
    pub node_ty: Type,
}

/// Validated Relay edge mapping metadata.
#[derive(Debug, Clone)]
pub(crate) struct RelayEdgeSpec {
    pub node_ty: Type,
}

/// Resolved build-time Relay mapping plan derived from SDL and [`RelayConfig`].
#[derive(Debug, Clone, Default)]
pub(crate) struct RelayPlan {
    pub connections: BTreeMap<String, RelayConnectionSpec>,
    pub edges: BTreeMap<String, RelayEdgeSpec>,
    pub uses_page_info: bool,
}

impl RelayPlan {
    pub(crate) fn is_empty(&self) -> bool {
        self.connections.is_empty()
    }

    pub(crate) fn is_builtin_object(&self, name: &str) -> bool {
        self.connections.contains_key(name)
            || self.edges.contains_key(name)
            || (self.uses_page_info && name == "PageInfo")
    }

    pub(crate) fn connection(&self, name: &str) -> Option<&RelayConnectionSpec> {
        self.connections.get(name)
    }

    pub(crate) fn edge(&self, name: &str) -> Option<&RelayEdgeSpec> {
        self.edges.get(name)
    }

    pub(crate) fn is_page_info(&self, name: &str) -> bool {
        self.uses_page_info && name == "PageInfo"
    }

    pub(crate) fn resolve(
        schema: &Valid<Schema>,
        config: &RelayConfig,
        root_types: &[&str],
    ) -> Result<Self, CodegenError> {
        if config.is_empty() {
            return Ok(Self::default());
        }

        let mut connections = BTreeMap::new();
        let mut edges = BTreeMap::new();

        for conn_name in &config.connections {
            if conn_name == "PageInfo" {
                return Err(CodegenError::new(
                    "Relay connection opt-in cannot target `PageInfo`",
                    schema,
                    schema.schema_definition.location(),
                ));
            }
            if root_types.contains(&conn_name.as_str()) {
                return Err(CodegenError::new(
                    format!("Relay connection `{conn_name}` cannot be a root operation type"),
                    schema,
                    schema.schema_definition.location(),
                ));
            }
            let Some(conn_obj) = schema.get_object(conn_name.as_str()) else {
                return Err(CodegenError::new(
                    format!(
                        "Relay connection `{conn_name}` was not found as an Object type in SDL"
                    ),
                    schema,
                    schema.schema_definition.location(),
                ));
            };

            for (field_name, field) in &conn_obj.fields {
                if field_name.as_str() != "edges" && field_name.as_str() != "pageInfo" {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped connection `{conn_name}` has extra field `{field_name}`; remove it from `relay_connection(...)` to implement a custom struct instead"
                        ),
                        schema,
                        field.location(),
                    ));
                }
                if !field.arguments.is_empty() {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped connection field `{conn_name}.{field_name}` must not declare arguments"
                        ),
                        schema,
                        field.location(),
                    ));
                }
            }

            let Some(edges_field) = conn_obj.fields.get("edges") else {
                return Err(CodegenError::new(
                    format!("Relay-mapped connection `{conn_name}` must define an `edges` field"),
                    schema,
                    conn_obj.location(),
                ));
            };
            let Some(page_info_field) = conn_obj.fields.get("pageInfo") else {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped connection `{conn_name}` must define a `pageInfo: PageInfo!` field"
                    ),
                    schema,
                    conn_obj.location(),
                ));
            };
            if !matches!(&page_info_field.ty, Type::NonNullNamed(name) if name.as_str() == "PageInfo")
            {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped connection `{conn_name}.pageInfo` must return `PageInfo!` (got `{}`)",
                        page_info_field.ty
                    ),
                    schema,
                    page_info_field.ty.inner_named_type().location(),
                ));
            }

            let edge_type_name = match &edges_field.ty {
                Type::List(inner) | Type::NonNullList(inner) => match inner.as_ref() {
                    Type::Named(name) | Type::NonNullNamed(name) => name.as_str().to_owned(),
                    _ => {
                        return Err(CodegenError::new(
                            format!(
                                "Relay-mapped connection `{conn_name}.edges` must be a single-level list of an Edge object (got `{}`)",
                                edges_field.ty
                            ),
                            schema,
                            edges_field.ty.inner_named_type().location(),
                        ));
                    }
                },
                _ => {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped connection `{conn_name}.edges` must return a list of an Edge object (got `{}`)",
                            edges_field.ty
                        ),
                        schema,
                        edges_field.ty.inner_named_type().location(),
                    ));
                }
            };

            if config.connections.contains(&edge_type_name) || edge_type_name == "PageInfo" {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped edge `{edge_type_name}` conflicts with a Connection type or `PageInfo`"
                    ),
                    schema,
                    edges_field.ty.inner_named_type().location(),
                ));
            }
            if root_types.contains(&edge_type_name.as_str()) {
                return Err(CodegenError::new(
                    format!("Relay-mapped edge `{edge_type_name}` cannot be a root operation type"),
                    schema,
                    edges_field.ty.inner_named_type().location(),
                ));
            }
            let Some(edge_obj) = schema.get_object(edge_type_name.as_str()) else {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped edge `{edge_type_name}` referenced by `{conn_name}.edges` must be an Object type"
                    ),
                    schema,
                    edges_field.ty.inner_named_type().location(),
                ));
            };

            for (field_name, field) in &edge_obj.fields {
                if field_name.as_str() != "node" && field_name.as_str() != "cursor" {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped edge `{edge_type_name}` has extra field `{field_name}`; remove `{conn_name}` from `relay_connection(...)` to implement custom structs instead"
                        ),
                        schema,
                        field.location(),
                    ));
                }
                if !field.arguments.is_empty() {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped edge field `{edge_type_name}.{field_name}` must not declare arguments"
                        ),
                        schema,
                        field.location(),
                    ));
                }
            }

            let Some(cursor_field) = edge_obj.fields.get("cursor") else {
                return Err(CodegenError::new(
                    format!("Relay-mapped edge `{edge_type_name}` must define a `cursor` field"),
                    schema,
                    edge_obj.location(),
                ));
            };
            if !matches!(&cursor_field.ty, Type::Named(name) | Type::NonNullNamed(name) if name.as_str() == "String")
            {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped edge `{edge_type_name}.cursor` must return `String` or `String!` (got `{}`)",
                        cursor_field.ty
                    ),
                    schema,
                    cursor_field.ty.inner_named_type().location(),
                ));
            }

            let Some(node_field) = edge_obj.fields.get("node") else {
                return Err(CodegenError::new(
                    format!("Relay-mapped edge `{edge_type_name}` must define a `node` field"),
                    schema,
                    edge_obj.location(),
                ));
            };
            let node_named = match &node_field.ty {
                Type::Named(name) | Type::NonNullNamed(name) => name,
                _ => {
                    return Err(CodegenError::new(
                        format!(
                            "Relay-mapped edge `{edge_type_name}.node` cannot return a list (got `{}`)",
                            node_field.ty
                        ),
                        schema,
                        node_field.ty.inner_named_type().location(),
                    ));
                }
            };
            if root_types.contains(&node_named.as_str()) {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped edge `{edge_type_name}.node` cannot return root operation type `{node_named}`"
                    ),
                    schema,
                    node_field.ty.inner_named_type().location(),
                ));
            }
            if !matches!(
                schema.types.get(node_named),
                Some(
                    ExtendedType::Scalar(_)
                        | ExtendedType::Enum(_)
                        | ExtendedType::Object(_)
                        | ExtendedType::Interface(_)
                        | ExtendedType::Union(_)
                )
            ) {
                return Err(CodegenError::new(
                    format!(
                        "Relay-mapped edge `{edge_type_name}.node` has unsupported type `{}`",
                        node_field.ty
                    ),
                    schema,
                    node_field.ty.inner_named_type().location(),
                ));
            }

            edges
                .entry(edge_type_name.clone())
                .or_insert_with(|| RelayEdgeSpec {
                    node_ty: node_field.ty.clone(),
                });
            connections.insert(
                conn_name.clone(),
                RelayConnectionSpec {
                    edge_type: edge_type_name,
                    node_ty: node_field.ty.clone(),
                },
            );
        }

        validate_page_info(schema, root_types)?;

        Ok(Self {
            connections,
            edges,
            uses_page_info: true,
        })
    }
}

fn validate_page_info(schema: &Valid<Schema>, root_types: &[&str]) -> Result<(), CodegenError> {
    if root_types.contains(&"PageInfo") {
        return Err(CodegenError::new(
            "`PageInfo` cannot be a root operation type when Relay connection mapping is enabled",
            schema,
            schema.schema_definition.location(),
        ));
    }
    let Some(page_info) = schema.get_object("PageInfo") else {
        return Err(CodegenError::new(
            "Relay connection mapping requires an Object type named `PageInfo` in SDL",
            schema,
            schema.schema_definition.location(),
        ));
    };

    let expected: [(&str, &str, bool); 4] = [
        ("hasPreviousPage", "Boolean", true),
        ("hasNextPage", "Boolean", true),
        ("startCursor", "String", false),
        ("endCursor", "String", false),
    ];

    for (field_name, field) in &page_info.fields {
        if !expected
            .iter()
            .any(|(name, _, _)| *name == field_name.as_str())
        {
            return Err(CodegenError::new(
                format!(
                    "Relay-mapped `PageInfo` has extra field `{field_name}`; remove `relay_connection(...)` opt-in to implement a custom `PageInfo` struct"
                ),
                schema,
                field.location(),
            ));
        }
        if !field.arguments.is_empty() {
            return Err(CodegenError::new(
                format!("Relay-mapped `PageInfo.{field_name}` must not declare arguments"),
                schema,
                field.location(),
            ));
        }
    }

    for (field_name, scalar_name, must_be_non_null) in expected {
        let Some(field) = page_info.fields.get(field_name) else {
            return Err(CodegenError::new(
                format!("Relay-mapped `PageInfo` must define field `{field_name}`"),
                schema,
                page_info.location(),
            ));
        };
        let valid_type = if must_be_non_null {
            matches!(&field.ty, Type::NonNullNamed(name) if name.as_str() == scalar_name)
        } else {
            matches!(&field.ty, Type::Named(name) if name.as_str() == scalar_name)
        };
        if !valid_type {
            let expected_str = if must_be_non_null {
                format!("{scalar_name}!")
            } else {
                scalar_name.to_owned()
            };
            return Err(CodegenError::new(
                format!(
                    "Relay-mapped `PageInfo.{field_name}` must return `{expected_str}` (got `{}`)",
                    field.ty
                ),
                schema,
                field.ty.inner_named_type().location(),
            ));
        }
    }

    Ok(())
}
