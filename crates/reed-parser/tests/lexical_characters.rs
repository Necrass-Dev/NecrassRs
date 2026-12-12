//! GraphQL September 2026, Source Text: characters that are significant or
//! ignored inside strings, comments, and between tokens.

use reed_parser::cst;
use reed_parser::cst::CstNode;
use reed_parser::Lexer;
use reed_parser::Parser;
use reed_parser::TokenKind;

/// The kind and text of every token, and the message of every lexer error.
fn lex(source: &str) -> (Vec<(TokenKind, &str)>, Vec<String>) {
    let (tokens, errors) = Lexer::new(source).lex();
    (
        tokens
            .iter()
            .map(|token| (token.kind(), token.data()))
            .collect(),
        errors
            .iter()
            .map(|error| error.message().to_string())
            .collect(),
    )
}

#[test]
fn control_characters_are_string_characters() {
    let source = "\"a\u{1}b\u{7f}c\"";
    assert_eq!(
        lex(source),
        (
            vec![(TokenKind::StringValue, source), (TokenKind::Eof, "")],
            vec![]
        )
    );

    let tree = Parser::new(&format!("{{ f(a: {source}) }}")).parse();
    assert_eq!(tree.errors().len(), 0);
    let value = tree
        .document()
        .syntax()
        .descendants()
        .find_map(cst::StringValue::cast)
        .unwrap();
    assert_eq!(String::from(value), "a\u{1}b\u{7f}c");
}

#[test]
fn control_characters_are_comment_characters() {
    assert_eq!(
        lex("# a\u{1}b\u{7f}c\nx"),
        (
            vec![
                (TokenKind::Comment, "# a\u{1}b\u{7f}c"),
                (TokenKind::Whitespace, "\n"),
                (TokenKind::Name, "x"),
                (TokenKind::Eof, ""),
            ],
            vec![]
        )
    );
}

#[test]
fn a_lone_carriage_return_terminates_a_comment() {
    assert_eq!(
        lex("# comment\rx"),
        (
            vec![
                (TokenKind::Comment, "# comment"),
                (TokenKind::Whitespace, "\r"),
                (TokenKind::Name, "x"),
                (TokenKind::Eof, ""),
            ],
            vec![]
        )
    );
}

#[test]
fn byte_order_mark_between_and_after_tokens_is_ignored() {
    assert_eq!(
        lex("a\u{feff}b\u{feff}"),
        (
            vec![
                (TokenKind::Name, "a"),
                (TokenKind::Whitespace, "\u{feff}"),
                (TokenKind::Name, "b"),
                (TokenKind::Whitespace, "\u{feff}"),
                (TokenKind::Eof, ""),
            ],
            vec![]
        )
    );

    let tree = Parser::new("{ a\u{feff}b }\u{feff}").parse();
    assert_eq!(tree.errors().len(), 0);
    let fields = tree
        .document()
        .syntax()
        .descendants()
        .filter_map(cst::Field::cast)
        .map(|field| field.name().unwrap().text().to_string())
        .collect::<Vec<_>>();
    assert_eq!(fields, ["a", "b"]);
}

#[test]
fn carriage_return_is_not_a_string_character() {
    for source in ["\"a\rb\"", "\"a\r\nb\""] {
        let (_, errors) = lex(source);
        assert_eq!(errors, ["unexpected line terminator"], "{source:?}");
    }
}

#[test]
fn line_terminator_in_string_is_reported_at_the_terminator() {
    for (source, index) in [
        ("\"a\rb\"", 2),
        ("\"a\r\nb\"", 2),
        ("{ f(a: \"xy\rz\") }", 10),
        ("{ f(a: \"xy\nz\") }", 10),
    ] {
        let (_, errors) = Lexer::new(source).lex();
        let [error] = errors.as_slice() else {
            panic!("{source:?}: {errors:?}");
        };
        assert_eq!(error.message(), "unexpected line terminator", "{source:?}");
        assert_eq!(error.index(), index, "{source:?}");
        assert_eq!(error.range(), index..index + 1, "{source:?}");
        // The data keeps the whole string token so the tree stays lossless.
        assert!(error.data().starts_with('"'), "{source:?}");
    }
}
