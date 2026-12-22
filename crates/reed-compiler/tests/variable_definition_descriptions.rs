use reed_compiler::ast;
use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;

const SCHEMA: &str = r#"
directive @d on VARIABLE_DEFINITION
type Query { a(x: Int): String }
"#;

fn variable_descriptions(doc: &ast::Document) -> Vec<Option<&str>> {
    doc.definitions
        .iter()
        .find_map(|def| match def {
            ast::Definition::OperationDefinition(op) => Some(
                op.variables
                    .iter()
                    .map(|v| v.description.as_deref())
                    .collect(),
            ),
            _ => None,
        })
        .expect("document should contain an operation")
}

#[test]
fn variable_definition_description_is_kept_and_printed() {
    let schema = Schema::parse_and_validate(SCHEMA, "schema.graphql").unwrap();
    let source = r#"query Q("d" $x: Int) { a(x: $x) }"#;

    let ast_doc = ast::Document::parse(source, "described.graphql").unwrap();
    assert_eq!(variable_descriptions(&ast_doc), [Some("d")]);

    let printed_ast = ast_doc.to_string();
    let reparsed_ast = ast::Document::parse(&printed_ast, "reparsed.graphql").unwrap();
    assert_eq!(variable_descriptions(&reparsed_ast), [Some("d")]);
    assert_eq!(reparsed_ast.to_string(), printed_ast);

    let exec_doc =
        ExecutableDocument::parse_and_validate(&schema, source, "described.graphql").unwrap();
    let exec_vars = &exec_doc.operations.get(Some("Q")).unwrap().variables;
    assert_eq!(exec_vars.len(), 1);
    assert_eq!(exec_vars[0].description.as_deref(), Some("d"));

    let printed_exec = exec_doc.to_string();
    assert_eq!(printed_exec, printed_ast);
    let reparsed_exec =
        ExecutableDocument::parse_and_validate(&schema, &printed_exec, "reparsed.graphql").unwrap();
    assert_eq!(
        reparsed_exec.operations.get(Some("Q")).unwrap().variables[0]
            .description
            .as_deref(),
        Some("d")
    );
}

#[test]
fn mixed_described_and_plain_variables_round_trip() {
    let schema = Schema::parse_and_validate(SCHEMA, "schema.graphql").unwrap();
    let source = r#"query Q("""first""" $x: Int, "second" $y: Int = 1 @d, $z: Int) { a(x: $x) b: a(x: $y) c: a(x: $z) }"#;

    let doc = ExecutableDocument::parse_and_validate(&schema, source, "mixed.graphql").unwrap();
    let vars = &doc.operations.get(Some("Q")).unwrap().variables;
    let descriptions: Vec<Option<&str>> = vars.iter().map(|v| v.description.as_deref()).collect();
    assert_eq!(descriptions, [Some("first"), Some("second"), None]);

    let printed = doc.to_string();
    assert_eq!(
        printed,
        concat!(
            "query Q(\n",
            "  \"\"\"first\"\"\"\n",
            "  $x: Int,\n",
            "  \"\"\"second\"\"\"\n",
            "  $y: Int = 1 @d,\n",
            "  $z: Int,\n",
            ") {\n",
            "  a(x: $x)\n",
            "  b: a(x: $y)\n",
            "  c: a(x: $z)\n",
            "}\n",
        )
    );

    let reparsed =
        ExecutableDocument::parse_and_validate(&schema, &printed, "reparsed.graphql").unwrap();
    let reparsed_descriptions: Vec<Option<&str>> = reparsed
        .operations
        .get(Some("Q"))
        .unwrap()
        .variables
        .iter()
        .map(|v| v.description.as_deref())
        .collect();
    assert_eq!(reparsed_descriptions, [Some("first"), Some("second"), None]);
    assert_eq!(reparsed.to_string(), printed);
}

#[test]
fn plain_variables_without_descriptions_stay_on_one_line() {
    let source = "query Q($x: Int @d, $y: Int = 1) { a(x: $x) }\n";
    let doc = ast::Document::parse(source, "plain.graphql").unwrap();
    assert_eq!(variable_descriptions(&doc), [None, None]);
    assert_eq!(
        doc.to_string(),
        "query Q($x: Int @d, $y: Int = 1) {\n  a(x: $x)\n}\n"
    );
}

#[test]
fn variable_descriptions_follow_block_string_and_control_char_escaping_rules() {
    let cases = [
        (
            r#"query Q("line 1\nline 2" $x: Int) { a(x: $x) }"#,
            "line 1\nline 2",
            "\"\"\"\n  line 1\n  line 2\n  \"\"\"",
        ),
        (
            r#"query Q("a\u0001b" $x: Int) { a(x: $x) }"#,
            "a\u{0001}b",
            "\"a\\u0001b\"",
        ),
        (
            r#"query Q("a\u007Fb" $x: Int) { a(x: $x) }"#,
            "a\u{007F}b",
            "\"a\\u007Fb\"",
        ),
        (
            r#"query Q("a\u0085b" $x: Int) { a(x: $x) }"#,
            "a\u{0085}b",
            "\"a\\u0085b\"",
        ),
        (
            r#"query Q("a\u009Fb" $x: Int) { a(x: $x) }"#,
            "a\u{009F}b",
            "\"a\\u009Fb\"",
        ),
    ];

    for (source, expected_value, expected_snippet) in cases {
        let doc = ast::Document::parse(source, "escaping.graphql").unwrap();
        assert_eq!(variable_descriptions(&doc), [Some(expected_value)]);

        let printed = doc.to_string();
        assert!(
            printed.contains(expected_snippet),
            "expected {printed:?} to contain {expected_snippet:?}"
        );

        let reparsed = ast::Document::parse(&printed, "reparsed.graphql").unwrap();
        assert_eq!(variable_descriptions(&reparsed), [Some(expected_value)]);
        assert_eq!(reparsed.to_string(), printed);
    }
}

#[test]
fn no_indent_serialization_preserves_variable_descriptions_on_one_line() {
    let source = r#"query Q("""first""" $x: Int, "second" $y: Int) { a(x: $x) }"#;
    let doc = ast::Document::parse(source, "single_line.graphql").unwrap();
    let printed = doc.serialize().no_indent().to_string();
    assert!(!printed.contains('\n'), "unexpected newline in {printed:?}");
    assert_eq!(
        printed,
        r#"query Q("first" $x: Int, "second" $y: Int) { a(x: $x) }"#,
    );

    let reparsed = ast::Document::parse(&printed, "reparsed.graphql").unwrap();
    assert_eq!(
        variable_descriptions(&reparsed),
        [Some("first"), Some("second")]
    );
}
