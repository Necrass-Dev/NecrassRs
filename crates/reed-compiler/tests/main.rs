mod clause_inventory;
mod conformance;
mod coordinate;
mod defaults;
mod directive_sdl_filter;
mod error_formatting;
mod executable;
mod extensions;
mod field_set;
mod field_type;
mod float_input;
mod introspection;
mod introspection_max_depth;
mod introspection_results;
mod literal_values;
mod locations;
mod merge_schemas;
/// Formerly in src/lib.rs
mod misc;
mod name;
mod one_of;
mod parser;
mod response_node_limit;
mod result_coercion;
mod schema;
mod schema_validation_rules;
mod serde;
mod validation;
mod variable_coercion;
mod variable_definition_descriptions;

#[path = "../examples/rename.rs"]
mod rename;
