use reed_compiler::parser::Parser;

#[test]
fn it_fails_validation_with_missing_ident() {
    let input = r#"
query {
  cat {
    name
  }
}

query getPet {
  cat {
    name
  }
}

query getOtherPet {
  cat {
    nickname
  }
}

type Query {
  cat: Cat
}

type Cat {
  name: String
  nickname: String
  meowVolume: Int
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains(
            "anonymous operation cannot be selected when the document contains other operations"
        ),
        "{errors}"
    );
}

#[test]
fn it_fails_validation_with_duplicate_operation_names() {
    let input = r#"
query getName {
  cat {
    name
  }
}

query getName {
  cat {
    name
    nickname
  }
}

type Query {
  cat: Pet
}

union CatOrDog = Cat | Dog

interface Pet {
  name: String
  nickname: String
}

type Dog implements Pet {
  name: String
  nickname: String
  barkVolume: Int
}

type Cat implements Pet {
  name: String
  nickname: String
  meowVolume: Int
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains("the operation `getName` is defined multiple times in the document"),
        "{errors}"
    );
}

#[test]
fn it_validates_unique_operation_names() {
    let input = r#"
query getCatName {
  cat {
    name
  }
}

query getPetNickname {
  cat {
    nickname
  }
}

type Query {
  cat: Pet
}

union CatOrDog = Cat | Dog

interface Pet {
  name: String
  nickname: String
}

type Dog implements Pet {
  name: String
  nickname: String
  barkVolume: Int
}

type Cat implements Pet {
  name: String
  nickname: String
  meowVolume: Int
}
"#;

    let (_schema, _executable) = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap();
}

#[test]
fn it_raises_an_error_for_illegal_operations() {
    let input = r#"
subscription sub {
  newMessage {
    body
    sender
  }
}

type Query {
  cat: Pet
}

union CatOrDog = Cat | Dog

interface Pet {
  name: String
}

type Dog implements Pet {
  name: String
  nickname: String
  barkVolume: Int
}

type Cat implements Pet {
  name: String
  nickname: String
  meowVolume: Int
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors
            .contains("`subscription` is not defined in the schema and is therefore not supported"),
        "{errors}"
    );
}

#[test]
fn subscription_allows_merged_root_fields_with_one_response_key() {
    let input = r#"
schema { query: Query subscription: Subscription }
type Query { ping: Int }
type Subscription { event: Int }

subscription {
  changed: event
  ...More
}

fragment More on Subscription {
  changed: event
}
"#;

    Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap();
}

fn subscription_errors(operations: &str) -> Vec<String> {
    let input =
        format!("type Query {{ a: Int }}\ntype Subscription {{ t: Int u: Int }}\n{operations}");
    match Parser::new().parse_mixed_validate(input, "schema.graphql") {
        Ok(_) => Vec::new(),
        Err(err) => err
            .iter()
            .map(|diagnostic| diagnostic.error.to_string())
            .collect(),
    }
}

#[test]
fn subscription_rejects_an_empty_root_selection_set() {
    assert_eq!(
        subscription_errors("subscription { }"),
        ["anonymous subscription must select exactly one root field"]
    );
    assert_eq!(
        subscription_errors("subscription sub { }"),
        ["subscription `sub` must select exactly one root field"]
    );
}

#[test]
fn subscription_rejects_zero_root_fields_through_fragments() {
    assert_eq!(
        subscription_errors("subscription { ...F } fragment F on Subscription { }"),
        ["anonymous subscription must select exactly one root field"]
    );
    assert_eq!(
        subscription_errors("subscription { ... on Subscription { } }"),
        ["anonymous subscription must select exactly one root field"]
    );
}

#[test]
fn subscription_without_a_root_field_reports_its_metadata() {
    for (operation, compat_message) in [
        (
            "subscription { }",
            "Anonymous Subscription must select only one top level field.",
        ),
        (
            "subscription sub { }",
            r#"Subscription "sub" must select only one top level field."#,
        ),
    ] {
        let input = format!("type Query {{ a: Int }}\ntype Subscription {{ t: Int }}\n{operation}");
        let errors = Parser::new()
            .parse_mixed_validate(input, "schema.graphql")
            .expect_err("a subscription without a root field is invalid");
        let diagnostics: Vec<_> = errors.iter().collect();
        assert_eq!(diagnostics.len(), 1, "{operation}");
        let error = &diagnostics[0].error;
        assert_eq!(
            error.unstable_error_name(),
            Some("SubscriptionSelectsNoRootField")
        );
        assert_eq!(
            error.unstable_compat_message().as_deref(),
            Some(compat_message)
        );
        let report = diagnostics[0].to_string();
        assert!(
            report.contains("subscription with no root fields"),
            "{report}"
        );
    }
}

#[test]
fn subscription_root_field_count_controls() {
    assert!(subscription_errors("subscription { t }").is_empty());
    assert!(
        subscription_errors("subscription { ...F } fragment F on Subscription { t }").is_empty()
    );
    assert_eq!(
        subscription_errors("subscription sub { t u }"),
        ["subscription `sub` can only have one root field"]
    );
    // A root field dropped as undefined still counts as the single root field.
    assert_eq!(
        subscription_errors("subscription { missing }"),
        ["type `Subscription` does not have a field `missing`"]
    );
}

#[test]
fn it_validates_fields_in_operations() {
    let input = r#"
query getProduct {
  name
  noName
  topProducts {
    inStock
    price
  }
}

type Query {
  name: String
  topProducts: Product
}

type Product {
  inStock: Boolean
  name: String
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains("`Query` does not have a field `noName`"),
        "{errors}"
    );
    assert!(
        errors.contains("type `Product` does not have a field `price`"),
        "{errors}"
    );
}
