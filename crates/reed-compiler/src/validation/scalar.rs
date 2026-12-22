use crate::ast;
use crate::schema;
use crate::validation::diagnostics::DiagnosticData;
use crate::validation::DiagnosticList;
use crate::Node;

pub(crate) fn validate_scalar_definition(
    diagnostics: &mut DiagnosticList,
    schema: &crate::Schema,
    scalar_def: &Node<schema::ScalarType>,
) {
    // Built-in scalar definitions are omitted, but extensions may still apply directives to them.
    super::directive::validate_directives(
        diagnostics,
        Some(schema),
        scalar_def
            .directives
            .iter()
            .map(|component| &component.node),
        ast::DirectiveLocation::Scalar,
        // scalars don't use variables
        Default::default(),
    );

    // Built-in scalars are specified by the GraphQL specification itself.
    //
    // Spec: https://spec.graphql.org/September2026/#sec-Scalars.Built-in-Scalars
    if scalar_def.is_built_in() {
        for specified_by in scalar_def.directives.get_all("specifiedBy") {
            diagnostics.push(
                specified_by.location(),
                DiagnosticData::BuiltInScalarSpecifiedBy {
                    name: scalar_def.name.clone(),
                },
            );
        }
    }
}
