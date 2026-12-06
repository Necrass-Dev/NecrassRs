//! GraphQL September 2026, Insignificant Commas: commas are ignored tokens and
//! may appear before and after every lexical token, like whitespace.

use reed_parser::cst::CstNode;
use reed_parser::Lexer;
use reed_parser::Parser;
use reed_parser::SyntaxKind;
use reed_parser::TokenKind;
use std::fs;
use std::path::Path;

/// The parse errors and the syntax tree without whitespace, comments, and commas.
fn significant_tree(source: &str) -> (usize, Vec<String>) {
    let tree = Parser::new(source).parse();
    let elements = tree
        .document()
        .syntax()
        .descendants_with_tokens()
        .filter(|element| {
            !matches!(
                element.kind(),
                SyntaxKind::WHITESPACE | SyntaxKind::COMMA | SyntaxKind::COMMENT
            )
        })
        .map(|element| match element.as_token() {
            Some(token) => format!("{:?} {:?}", token.kind(), token.text()),
            None => format!("{:?}", element.kind()),
        })
        .collect();
    (tree.errors().len(), elements)
}

/// Inserts a comma after every token that is not already ignored.
fn with_commas_between_tokens(source: &str) -> String {
    let mut output = String::with_capacity(source.len() * 2);
    for token in Lexer::new(source) {
        let token = token.expect("the fixture lexes without errors");
        output.push_str(token.data());
        if !matches!(
            token.kind(),
            TokenKind::Whitespace | TokenKind::Comment | TokenKind::Comma | TokenKind::Eof
        ) {
            output.push(',');
        }
    }
    output
}

fn assert_comma_is_insignificant(with_comma: &str, without_comma: &str) {
    let expected = significant_tree(without_comma);
    assert_eq!(
        expected.0, 0,
        "{without_comma:?} should parse without errors"
    );
    assert_eq!(
        significant_tree(with_comma),
        expected,
        "{with_comma:?} should parse like {without_comma:?}"
    );
}

#[test]
fn comma_between_an_alias_and_its_colon() {
    assert_comma_is_insignificant("{ x , : a }", "{ x : a }");
}

#[test]
fn comma_after_a_fragment_spread_token() {
    assert_comma_is_insignificant(
        "{ ..., F } fragment F on Query { a }",
        "{ ... F } fragment F on Query { a }",
    );
    assert_comma_is_insignificant("{ ..., on Query { a } }", "{ ... on Query { a } }");
}

#[test]
fn comma_after_a_definition_description() {
    assert_comma_is_insignificant("\"d\",query Q { a }", "\"d\" query Q { a }");
    assert_comma_is_insignificant("\"d\",type Query { a: Int }", "\"d\" type Query { a: Int }");
}

#[test]
fn comma_after_extend() {
    assert_comma_is_insignificant(
        "type Query { a: Int } directive @d on OBJECT extend,type Query @d",
        "type Query { a: Int } directive @d on OBJECT extend type Query @d",
    );
}

#[test]
fn commas_between_every_token_of_every_valid_fixture() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_data/parser/ok");
    let mut fixtures = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "graphql")
        })
        .collect::<Vec<_>>();
    fixtures.sort();
    assert!(!fixtures.is_empty(), "no fixtures in {}", dir.display());

    let mut changed = Vec::new();
    for path in fixtures {
        let source = fs::read_to_string(&path).unwrap();
        let expected = significant_tree(&source);
        assert_eq!(
            expected.0,
            0,
            "{} should parse without errors",
            path.display()
        );
        if significant_tree(&with_commas_between_tokens(&source)) != expected {
            changed.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    assert!(
        changed.is_empty(),
        "commas between tokens changed the parse of: {changed:#?}"
    );
}
