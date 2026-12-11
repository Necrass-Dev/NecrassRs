use expect_test::expect;
use reed_compiler::parser::Parser;
use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;

/// Build a chain of `size` fragments where each fragment recurses into a field and applies the
/// next fragment in the chain.
fn build_fragment_chain(size: usize) -> String {
    let mut query = r#"
      query Introspection{
        __schema {
           types {
            ...typeFragment1
          }
        }
      }
    "#
    .to_string();

    for i in 1..size {
        query.push_str(&format!(
            "
          fragment typeFragment{i} on __Type {{
            ofType {{
              ...typeFragment{}
            }}
          }}",
            i + 1
        ));
    }
    query.push_str(&format!(
        "
          fragment typeFragment{size} on __Type {{
            ofType {{
              name
            }}
          }}"
    ));

    query
}

/// Build a chain of `size` fragments where each fragment applies the next fragment in the chain,
/// without going into nested fields.
fn build_flat_fragment_chain(size: usize) -> String {
    let mut query = r#"
      query Introspection{
        __schema {
          types {
            ...typeFragment1
          }
        }
      }
    "#
    .to_string();

    for i in 1..size {
        query.push_str(&format!(
            "
          fragment typeFragment{i} on __Type {{
            ...typeFragment{}
          }}",
            i + 1
        ));
    }
    query.push_str(&format!(
        "
          fragment typeFragment{size} on __Type {{
            name
          }}"
    ));

    query
}

fn build_directive_chain(size: usize) -> String {
    let mut schema = r#"
      type Query {
        field: Int! @directive(arg: true)
      }

      directive @directive(arg: Boolean @argDir1) on FIELD_DEFINITION
    "#
    .to_string();

    for i in 1..size {
        schema.push_str(&format!(
            "
            directive @argDir{i}(arg: Boolean @argDir{}) on ARGUMENT_DEFINITION
            ",
            i + 1
        ));
    }
    schema.push_str(&format!(
        "
        directive @argDir{size}(arg: Boolean) on ARGUMENT_DEFINITION
          "
    ));

    schema
}

fn build_input_object_chain(size: usize) -> String {
    let mut schema = r#"
      type Query {
        field(arg: VeryVeryDeep): Boolean
      }

      input VeryVeryDeep {
        nest: VeryVeryDeep1!
      }
    "#
    .to_string();

    for i in 1..size {
        schema.push_str(&format!(
            "
            input VeryVeryDeep{i} {{ nest: VeryVeryDeep{}! }}
            ",
            i + 1
        ));
    }
    schema.push_str(&format!(
        "
        input VeryVeryDeep{size} {{ final: Boolean }}
          "
    ));

    schema
}

/// Returns a deeply nested selection set with a conflict in its leaf fields.
fn build_nested_selection(depth: usize) -> String {
    format!(
        "query {}{}{}",
        "{ recur\n".repeat(depth),
        "{ leaf(arg: true) leaf(arg: false) }",
        "\n}".repeat(depth),
    )
}

#[test]
fn long_nested_fragment_chains_do_not_overflow_stack() {
    // Build a query that applies 1K fragments
    // Validating it would take a lot of recursion and blow the stack
    let query = build_fragment_chain(1_000);

    let errors = Parser::new()
        .parse_mixed_validate(
            format!(
                "type Query {{ a: Int }}
            {query}"
            ),
            "overflow.graphql",
        )
        .expect_err("must have recursion errors");

    let expected = expect_test::expect![[r#"
        Error: too much recursion
    "#]];
    expected.assert_eq(&errors.to_string());
}

#[test]
fn long_flat_fragment_chains_do_not_overflow_stack() {
    // Build a query that applies 10K fragments
    // Validating it would take a lot of recursion and blow the stack
    let query = build_flat_fragment_chain(10_000);

    let errors = Parser::new()
        .parse_mixed_validate(
            format!(
                "type Query {{ a: Int }}
            {query}"
            ),
            "overflow.graphql",
        )
        .expect_err("must have recursion errors");

    let expected = expect_test::expect![[r#"
        Error: too much recursion
    "#]];
    expected.assert_eq(&errors.to_string());
}

#[test]
fn long_flat_fragment_chains_do_not_overflow_stack_in_subscriptions() {
    // Build a subscription that applies 10K fragments
    // Validating it would take a lot of recursion and blow the stack
    let size = 10_000;
    let mut query = r#"
      subscription {
        ...subscriptionFragment1
      }
    "#
    .to_string();

    for i in 1..size {
        query.push_str(&format!(
            "
          fragment subscriptionFragment{i} on Subscription {{
            ...subscriptionFragment{}
          }}",
            i + 1
        ));
    }
    query.push_str(&format!(
        "
          fragment subscriptionFragment{size} on Subscription {{
            a
          }}"
    ));

    let errors = Parser::new()
        .parse_mixed_validate(
            format!(
                "
            type Query {{ notUsed: Int }}
            type Subscription {{ a: Int }}
            {query}"
            ),
            "overflow.graphql",
        )
        .expect_err("must have recursion errors");

    let expected = expect_test::expect![[r#"
        Error: too much recursion
    "#]];
    expected.assert_eq(&errors.to_string());
}

#[test]
fn not_long_enough_fragment_chain_applies_correctly() {
    // Stay just under the recursion limit
    let query = build_fragment_chain(99);

    Parser::new()
        .parse_mixed_validate(
            format!(
                "type Query {{ a: Int }}
            {query}"
            ),
            "no_overflow.graphql",
        )
        .expect("must not have recursion errors");
}

#[test]
fn long_directive_chains_do_not_overflow_stack() {
    // Build a schema that defines hundreds of directives that all use each other in their
    // argument list
    // Validating it would take a lot of recursion and a lot of time
    let schema = build_directive_chain(500);

    let partial = reed_compiler::Schema::parse_and_validate(schema, "directives.graphql")
        .expect_err("must have recursion errors");

    assert_eq!(partial.errors.len(), 469);
}

#[test]
fn not_long_enough_directive_chain_applies_correctly() {
    // Stay just under the recursion limit
    let schema = build_directive_chain(31);

    let _schema = reed_compiler::Schema::parse_and_validate(schema, "directives.graphql")
        .expect("must not have recursion errors");
}

#[test]
fn long_input_object_chains_do_not_overflow_stack() {
    // Build a very deeply nested input object
    // Validating it would take a lot of recursion and a lot of time
    let schema = build_input_object_chain(500);

    let partial = reed_compiler::Schema::parse_and_validate(schema, "input_objects.graphql")
        .expect_err("must have recursion errors");

    // The final 199 input objects do not cause recursion errors because the chain is less than 200
    // directives deep.
    assert_eq!(partial.errors.len(), 469);
}

#[test]
fn not_long_enough_input_object_chain_applies_correctly() {
    // Stay just under the recursion limit
    let schema = build_input_object_chain(31);

    let _schema = reed_compiler::Schema::parse_and_validate(schema, "input_objects.graphql")
        .expect("must not have recursion errors");
}

#[test]
fn deeply_nested_selection_bails_out() {
    // This test relies on implementation details to ensure that the correct recursion limit is
    // tested.
    // The parser has a recursion limit that applies to parsing nested selection sets. So we build
    // a nested selection set that is below this limit.
    // Field merging validation has its own recursion limit that is much lower. We test this limit
    // by writing a conflicting field selection at a nesting level that is too deep for the field
    // merging validation, but not deep enough to cause a parser bailout.
    // If this test fails, it may be due to a change in the hardcoded limits, and removing or
    // replacing this test may be appropriate.

    let schema = r#"
type Recur {
  recur: Recur
  leaf(arg: Boolean): Int
}
type Query {
  recur: Recur
}
    "#;

    let query = build_nested_selection(400);

    let errors = Parser::new()
        .parse_mixed_validate(format!("{schema}\n{query}"), "selection.graphql")
        .expect_err("must have validation error");

    expect![[r#"
        Error: too much recursion
    "#]]
    .assert_eq(&errors.to_string());
}

#[test]
fn handles_directive_with_nested_input_types() {
    let schema = r#"
directive @custom(input: NestedInput) on OBJECT | INTERFACE

input NestedInput {
    name: String
    nested: NestedInput
}

type Query {
  foo: String
}
"#;

    let input_executable = r#"
query {
    foo
}
"#;

    let schema = Schema::parse_and_validate(schema, "schema.graphql").unwrap();
    ExecutableDocument::parse_and_validate(&schema, input_executable, "query.graphql").unwrap();
}

/// Validates a schema on another thread and fails when validation does not finish in time,
/// instead of hanging the test run on work that grows exponentially.
fn validate_in_time(schema: String) -> Result<(), Vec<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = Schema::parse_and_validate(schema, "schema.graphql")
            .map(drop)
            .map_err(|errors| {
                errors
                    .errors
                    .iter()
                    .map(|error| error.to_json().message)
                    .collect()
            });
        let _ = sender.send(result);
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("validation must not revisit shared references once per path")
}

/// Input objects `Shared0` to `Shared{levels}` where every level references the next one through
/// two required fields. Every path is at most `levels + 1` names long, but the number of paths
/// doubles with each level.
fn build_input_object_dag(levels: usize) -> String {
    let mut schema = String::from("type Query { field(arg: Shared0): Int }\n");
    for i in 0..levels {
        let next = i + 1;
        schema.push_str(&format!(
            "input Shared{i} {{ left: Shared{next}! right: Shared{next}! }}\n"
        ));
    }
    schema.push_str(&format!("input Shared{levels} {{ leaf: Int }}\n"));
    schema
}

#[test]
fn input_object_reference_dags_are_validated_once_per_type() {
    validate_in_time(build_input_object_dag(31)).expect("the input objects are not recursive");
}

#[test]
fn directive_argument_input_object_dags_are_validated_once_per_type() {
    let mut schema = build_input_object_dag(31);
    schema.push_str("directive @shared(arg: Shared0) on FIELD_DEFINITION\n");
    validate_in_time(schema).expect("the directive is not recursive");
}

#[test]
fn directive_reference_dags_are_validated_once_per_definition() {
    // Every directive takes two arguments of a scalar that applies the previous directive.
    let mut schema = String::from(
        "type Query { field: Int }\ndirective @shared0 on SCALAR\nscalar Shared0 @shared0\n",
    );
    for i in 1..=30 {
        let previous = i - 1;
        schema.push_str(&format!(
            "directive @shared{i}(left: Shared{previous}, right: Shared{previous}) on SCALAR\n\
             scalar Shared{i} @shared{i}\n"
        ));
    }
    validate_in_time(schema).expect("the directives are not recursive");
}

#[test]
fn one_of_reference_dags_without_a_finite_value_are_rejected_once_per_type() {
    // Every alternative leads to the next level, and the last level only leads back to the first,
    // so no input object accepts a finite value and every alternative of every level fails.
    let levels = 30;
    let mut schema = String::from("type Query { field(arg: Shared0): Int }\n");
    for i in 0..levels {
        let next = i + 1;
        schema.push_str(&format!(
            "input Shared{i} @oneOf {{ left: Shared{next} right: Shared{next} }}\n"
        ));
    }
    schema.push_str(&format!(
        "input Shared{levels} @oneOf {{ back: Shared0 }}\n"
    ));

    let errors = validate_in_time(schema).expect_err("no input object has a finite value");
    let expected: Vec<_> = (0..=levels)
        .map(|i| format!("`Shared{i}` input object cannot reference itself"))
        .collect();
    assert_eq!(errors, expected);
}

#[test]
fn one_of_alternative_through_a_type_on_the_current_path_is_finite() {
    // `Through` is first reached from `Choice`, which is still being checked at that point. It
    // has a finite value once `Choice` chooses `value`, so `Root` must accept a finite value too.
    validate_in_time(
        "input Root { choice: Choice! through: Through! } \
         input Choice @oneOf { through: Through value: Int } \
         input Through { choice: Choice! } \
         type Query { field(arg: Root): Int }"
            .to_string(),
    )
    .expect("every input object has a finite value");
}
