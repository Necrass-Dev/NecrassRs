//! GraphQL September 2026, Input Values: a variable is not a constant value at
//! any depth of a constant list or input object.

use reed_parser::Parser;

/// The message and byte offset of the first parse error.
fn first_error(source: &str) -> Option<(String, usize)> {
    let tree = Parser::new(source).parse();
    tree.errors()
        .next()
        .map(|error| (error.message().to_string(), error.index()))
}

#[test]
fn variables_nested_in_constant_values_are_rejected() {
    for source in [
        "query Q($a: [Int] = [1, $b]) { f }",
        "query Q($a: In = {x: $b}) { f }",
        "query Q($a: In = {x: {y: [$b]}}) { f }",
        "query Q($a: Int @d(x: [$b])) { f }",
    ] {
        assert_eq!(
            first_error(source),
            Some((
                "unexpected variable value in a Const context".to_string(),
                source.rfind('$').unwrap()
            )),
            "{source}"
        );
    }
}

#[test]
fn variables_nested_in_non_constant_values_are_accepted() {
    let tree =
        Parser::new("query Q($b: Int) { f(a: [1, $b], o: {x: {y: [$b]}}) @d(x: [$b]) }").parse();
    assert_eq!(tree.errors().len(), 0);
}
