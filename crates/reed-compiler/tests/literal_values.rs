//! GraphQL September 2026, Input Values: values produced from literals.
use reed_compiler::ast;

/// The default value of the only variable of the only operation in `source`.
fn default_value(source: &str) -> ast::Value {
    let document = ast::Document::parse(source, "request.graphql").unwrap();
    let ast::Definition::OperationDefinition(operation) = &document.definitions[0] else {
        panic!("expected an operation");
    };
    (**operation.variables[0].default_value.as_ref().unwrap()).clone()
}

fn block_string(raw: &str) -> String {
    let source = format!("query Q($s: String = \"\"\"{raw}\"\"\") {{ f }}");
    default_value(&source).as_str().unwrap().to_owned()
}

#[test]
fn empty_block_string() {
    assert_eq!(block_string(""), "");
}

#[test]
fn block_string_first_line_is_excluded_from_common_indentation() {
    assert_eq!(
        block_string("first\n    second\n      third"),
        "first\nsecond\n  third"
    );
}

#[test]
fn block_string_tab_is_indentation() {
    assert_eq!(block_string("\n\t\tfirst\n\tsecond\n"), "\tfirst\nsecond");
}

#[test]
fn block_string_no_break_space_is_not_indentation() {
    assert_eq!(
        block_string("\n\u{a0} first\n  second\n"),
        "\u{a0} first\n  second"
    );
}

#[test]
fn consecutive_commas_in_a_list_separate_two_items() {
    let value = default_value("query Q($l: [Int] = [1,,2]) { f }");
    let items = value
        .as_list()
        .unwrap()
        .iter()
        .map(|item| item.to_i32())
        .collect::<Vec<_>>();
    assert_eq!(items, [Some(1), Some(2)]);
}
