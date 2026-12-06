use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;

const SCHEMA: &str = "type Query { a(x: Int): String }";

#[test]
fn variable_definition_descriptions_are_accepted_and_not_kept() {
    let schema = Schema::parse_and_validate(SCHEMA, "schema.graphql").unwrap();
    let described = ExecutableDocument::parse_and_validate(
        &schema,
        r#"query Q("d" $x: Int, """e""" $y: Int = 1) { a(x: $x) b: a(x: $y) }"#,
        "described.graphql",
    )
    .unwrap();
    let plain = ExecutableDocument::parse_and_validate(
        &schema,
        "query Q($x: Int, $y: Int = 1) { a(x: $x) b: a(x: $y) }",
        "plain.graphql",
    )
    .unwrap();

    let variables = &described.operations.get(Some("Q")).unwrap().variables;
    let names: Vec<&str> = variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["x", "y"]);
    // The AST has no field for a variable description yet (#124), so the
    // description is dropped and the printed document matches the plain one.
    assert_eq!(described.to_string(), plain.to_string());
}
