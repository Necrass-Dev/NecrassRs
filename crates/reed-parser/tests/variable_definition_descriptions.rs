//! GraphQL September 2026: `VariableDefinition : Description? Variable : Type
//! DefaultValue? Directives[Const]?`.

use reed_parser::cst;
use reed_parser::cst::CstNode;
use reed_parser::Parser;
use reed_parser::SyntaxKind;

/// The parse error count and the description of each variable definition, in order.
fn variable_descriptions(source: &str) -> (usize, Vec<Option<String>>) {
    let tree = Parser::new(source).parse();
    let descriptions = tree
        .document()
        .syntax()
        .descendants()
        .filter_map(cst::VariableDefinition::cast)
        .map(|definition| {
            definition
                .syntax()
                .children()
                .find(|child| child.kind() == SyntaxKind::DESCRIPTION)
                .and_then(|description| description.descendants().find_map(cst::StringValue::cast))
                .map(String::from)
        })
        .collect();
    (tree.errors().len(), descriptions)
}

#[test]
fn a_variable_definition_accepts_a_description() {
    assert_eq!(
        variable_descriptions(r#"query Q("d" $x: Int) { a(x: $x) }"#),
        (0, vec![Some("d".to_owned())])
    );
}

#[test]
fn descriptions_apply_to_each_variable_definition() {
    assert_eq!(
        variable_descriptions(
            r#"query Q("""first""" $x: Int, "second" $y: Int = 1 @d, $z: Int) { a }"#
        ),
        (
            0,
            vec![Some("first".to_owned()), Some("second".to_owned()), None]
        )
    );
}

#[test]
fn a_description_must_precede_a_variable() {
    for source in [
        r#"query Q("d") { a }"#,
        r#"query Q("d" "e" $x: Int) { a }"#,
        r#"query Q($x: Int "d") { a }"#,
        r#"query Q("d" x: Int) { a }"#,
    ] {
        let (errors, _) = variable_descriptions(source);
        assert!(errors > 0, "{source:?} should be a syntax error");
    }
}
