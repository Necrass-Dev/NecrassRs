//! Input object literal validation indexes supplied fields instead of rescanning them.

use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;

fn wide_schema(width: usize) -> reed_compiler::validation::Valid<Schema> {
    let fields = (0..width)
        .map(|index| format!("f{index}: Int"))
        .collect::<Vec<_>>()
        .join(" ");
    Schema::parse_and_validate(
        format!("input Wide {{ {fields} }} type Query {{ q(arg: Wide): Int }}"),
        "schema.graphql",
    )
    .unwrap()
}

fn wide_literal_validation_time(width: usize) -> std::time::Duration {
    let schema = wide_schema(width);
    // Reverse order so that no field is found at the position a scan would try first.
    let fields = (0..width)
        .rev()
        .map(|index| format!("f{index}: {index}"))
        .collect::<Vec<_>>()
        .join(" ");
    let source = format!("{{ q(arg: {{ {fields} }}) }}");
    // The fastest of several runs filters out scheduling noise.
    (0..3)
        .map(|_| {
            let start = std::time::Instant::now();
            let result =
                ExecutableDocument::parse_and_validate(&schema, source.as_str(), "query.graphql");
            let elapsed = start.elapsed();
            result.unwrap();
            elapsed
        })
        .min()
        .unwrap()
}

#[test]
fn wide_input_object_literal_validation_scales_linearly() {
    let small = wide_literal_validation_time(4_000);
    let large = wide_literal_validation_time(12_000);

    assert!(
        large < small * 5,
        "validating a 3x wider input object took {large:?} versus {small:?}"
    );
}

fn errors(source: &str) -> String {
    let schema = Schema::parse_and_validate(
        "input Filter { required: Int! optional: Int } type Query { q(filter: Filter): Int }",
        "schema.graphql",
    )
    .unwrap();
    ExecutableDocument::parse_and_validate(&schema, source, "query.graphql")
        .unwrap_err()
        .errors
        .to_string()
}

/// Duplicate input fields are reported by 5.6.3. The remaining rules validate the first
/// occurrence, and treat a required field as missing when any occurrence is null.
#[test]
fn duplicate_input_fields_keep_first_value_and_any_null_semantics() {
    let duplicate = "Error: the value `required` is defined multiple times";
    let missing = "Error: the required field `Filter.required` is not provided";
    let cases = [
        (
            "{ q(filter: {required: 1, required: null}) }",
            vec![missing, duplicate],
        ),
        (
            "{ q(filter: {required: null, required: 1}) }",
            vec![
                missing,
                "Error: expected value of type Int!, found null",
                duplicate,
            ],
        ),
        (
            "{ q(filter: {required: \"x\", required: 1}) }",
            vec![
                "Error: expected value of type Int!, found a string",
                duplicate,
            ],
        ),
        (
            "{ q(filter: {required: 1, required: \"x\"}) }",
            vec![duplicate],
        ),
    ];

    for (source, expected) in cases {
        let errors = errors(source);
        let headlines: Vec<_> = errors
            .lines()
            .filter(|line| line.starts_with("Error:"))
            .collect();
        assert_eq!(headlines, expected, "{source}");
    }
}

fn merge_errors(width: usize, conflicting_key: Option<usize>) -> Vec<String> {
    let schema = wide_schema(width);
    let forward = (0..width)
        .map(|index| format!("f{index}: {index}"))
        .collect::<Vec<_>>()
        .join(" ");
    // The second field lists the same keys in reverse order, optionally with one changed value.
    let backward = (0..width)
        .rev()
        .map(|index| {
            let value = if Some(index) == conflicting_key {
                index + 1
            } else {
                index
            };
            format!("f{index}: {value}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    let source = format!("{{ a: q(arg: {{ {forward} }}) a: q(arg: {{ {backward} }}) }}");
    match ExecutableDocument::parse_and_validate(&schema, source, "query.graphql") {
        Ok(_) => Vec::new(),
        Err(errors) => errors
            .errors
            .iter()
            .map(|error| error.error.to_string())
            .collect(),
    }
}

/// Field merging compares object arguments by key regardless of order, for both small objects
/// and objects wide enough to be indexed.
#[test]
fn merged_object_arguments_compare_by_key() {
    for width in [3, 21, 100] {
        assert_eq!(
            merge_errors(width, None),
            Vec::<String>::new(),
            "width {width}"
        );
        let errors = merge_errors(width, Some(width / 2));
        assert_eq!(
            errors,
            ["operation must not provide conflicting field arguments for the same name `q`"],
            "width {width}"
        );
    }
}

#[test]
fn wide_merged_object_arguments_compare_linearly() {
    // The fastest of several runs filters out scheduling noise.
    let elapsed = |width: usize| {
        (0..3)
            .map(|_| {
                let start = std::time::Instant::now();
                assert_eq!(merge_errors(width, None), Vec::<String>::new());
                start.elapsed()
            })
            .min()
            .unwrap()
    };
    let small = elapsed(4_000);
    let large = elapsed(12_000);

    assert!(
        large < small * 5,
        "merging 3x wider object arguments took {large:?} versus {small:?}"
    );
}
