//! Document validation rules that previously had no asserting test.
//!
//! Rejections assert the diagnostic messages, and each rule with two sides also
//! asserts the accepted form. "Spec example" marks a document taken from the
//! Validation section of GraphQL September 2026.
use reed_compiler::ExecutableDocument;
use reed_compiler::Schema;

/// The example schema of the Validation section of GraphQL September 2026.
const SPEC_SCHEMA: &str = r#"
type Query {
  dog: Dog
  findDog(searchBy: FindDogInput): Dog
}

type Mutation {
  addPet(pet: PetInput!): Pet
  addPets(pets: [PetInput!]!): [Pet]
}

enum DogCommand {
  SIT
  DOWN
  HEEL
}

type Dog implements Pet {
  name: String!
  nickname: String
  barkVolume: Int
  doesKnowCommand(dogCommand: DogCommand!): Boolean!
  isHouseTrained(atOtherHomes: Boolean): Boolean!
  owner: Human
}

interface Sentient {
  name: String!
}

interface Pet {
  name: String!
}

type Alien implements Sentient {
  name: String!
  homePlanet: String
}

type Human implements Sentient {
  name: String!
  pets: [Pet!]
}

enum CatCommand {
  JUMP
}

type Cat implements Pet {
  name: String!
  nickname: String
  doesKnowCommand(catCommand: CatCommand!): Boolean!
  meowVolume: Int
}

union CatOrDog = Cat | Dog
union DogOrHuman = Dog | Human
union HumanOrAlien = Human | Alien

input FindDogInput {
  name: String
  owner: String
}

input CatInput {
  name: String!
  nickname: String
  meowVolume: Int
}

input DogInput {
  name: String!
  nickname: String
  barkVolume: Int
}

input PetInput @oneOf {
  cat: CatInput
  dog: DogInput
}
"#;

const SCHEMA: &str = r#"
type Query {
  f(int: Int, float: Float, string: String, boolean: Boolean, id: ID, e: E, l: [Int]): Int
  pet: Pet
}
type Subscription { t: Int }
enum E { A }
enum DogKind { A }
enum CatKind { A }
enum Color { A }
interface Pet { name(surname: Boolean): String }
type Dog implements Pet { name(surname: Boolean): String nickname: String kind: DogKind color: Color }
type Cat implements Pet { name(surname: Boolean): String nickname: String kind: CatKind color: Color friend: Pet }
directive @unique on QUERY | FRAGMENT_DEFINITION | FRAGMENT_SPREAD | INLINE_FRAGMENT | VARIABLE_DEFINITION
directive @repeated repeatable on QUERY | FRAGMENT_DEFINITION | FRAGMENT_SPREAD | INLINE_FRAGMENT | VARIABLE_DEFINITION
"#;

/// Validates `document` against `schema` and returns the diagnostic messages.
#[track_caller]
fn errors(schema: &str, document: &str) -> Vec<String> {
    let schema = Schema::parse_and_validate(schema, "schema.graphql").unwrap();
    match ExecutableDocument::parse_and_validate(&schema, document, "query.graphql") {
        Ok(_) => Vec::new(),
        Err(invalid) => invalid
            .errors
            .iter()
            .map(|diagnostic| diagnostic.error.to_string())
            .collect(),
    }
}

#[track_caller]
fn assert_valid(schema: &str, document: &str) {
    let errors = errors(schema, document);
    assert!(errors.is_empty(), "{document}: {errors:#?}");
}

#[test]
fn anonymous_mutation_requires_a_mutation_root() {
    assert_eq!(
        errors("type Query { a: Int }", "mutation { a }"),
        ["`mutation` root operation type is not defined"]
    );
    assert_valid(
        "type Query { a: Int } type Mutation { a: Int }",
        "mutation { a }",
    );
}

#[test]
fn operation_names_are_unique_across_operation_types() {
    // Spec example `dogOperation`, which selects `mutateDog`; the example schema has no
    // such field, so the mutation selects `addPet` instead.
    let document = r#"
        query dogOperation { dog { name } }
        mutation dogOperation { addPet(pet: { dog: { name: "Rex" } }) { name } }
    "#;
    assert_eq!(
        errors(SPEC_SCHEMA, document),
        ["the operation `dogOperation` is defined multiple times in the document"]
    );
    assert_valid(
        SPEC_SCHEMA,
        &document.replace("mutation dogOperation", "mutation addDog"),
    );
}

#[test]
fn anonymous_operation_after_a_named_operation_is_rejected() {
    assert_eq!(
        errors(
            SPEC_SCHEMA,
            "query getName { dog { name } } { dog { name } }"
        ),
        ["anonymous operation cannot be selected when the document contains other operations"]
    );
    assert_valid(SPEC_SCHEMA, "{ dog { name } }");
}

#[test]
fn leaf_and_composite_fields_cannot_share_a_response_name() {
    // Different parent object types, so only the response shapes are compared.
    for document in [
        "{ pet { ... on Dog { x: kind } ... on Cat { x: friend { name } } } }",
        "{ pet { ... on Cat { x: friend { name } } ... on Dog { x: kind } } }",
    ] {
        assert_eq!(
            errors(SCHEMA, document),
            ["operation must not select different types using the same name `x`"],
            "{document}"
        );
    }
    assert_valid(
        SCHEMA,
        "{ pet { ... on Dog { x: color } ... on Cat { x: color } } }",
    );
}

#[test]
fn enum_fields_of_different_types_cannot_share_a_response_name() {
    assert_eq!(
        errors(
            SCHEMA,
            "{ pet { ... on Dog { kind } ... on Cat { kind } } }"
        ),
        ["operation must not select different types using the same name `kind`"]
    );
    assert_valid(
        SCHEMA,
        "{ pet { ... on Dog { color } ... on Cat { color } } }",
    );
}

#[test]
fn fields_under_abstract_and_object_parents_must_be_identical() {
    assert_eq!(
        errors(
            SCHEMA,
            "{ pet { name(surname: true) ... on Dog { name(surname: false) } } }"
        ),
        ["operation must not provide conflicting field arguments for the same name `name`"]
    );
    assert_eq!(
        errors(SCHEMA, "{ pet { x: name ... on Dog { x: nickname } } }"),
        ["cannot select different fields into the same alias `x`"]
    );
    // Two different object parents can never apply to the same object.
    assert_valid(
        SCHEMA,
        "{ pet { ... on Dog { x: name(surname: true) } ... on Cat { x: nickname } } }",
    );
}

#[test]
fn merged_field_arguments_compare_every_literal_kind() {
    for (left, right) in [
        ("int: null", "int: 1"),
        ("int: 1", "int: null"),
        (r#"string: "a""#, r#"string: "b""#),
        ("float: 1.5", "float: 2.5"),
        ("l: [1]", "l: [2]"),
    ] {
        let document = format!("{{ a: f({left}) a: f({right}) }}");
        assert_eq!(
            errors(SCHEMA, &document),
            ["operation must not provide conflicting field arguments for the same name `f`"],
            "{document}"
        );
    }
    for argument in ["int: null", r#"string: "a""#, "float: 1.5", "l: [1]"] {
        assert_valid(SCHEMA, &format!("{{ a: f({argument}) a: f({argument}) }}"));
    }
}

#[test]
fn required_directive_argument_rejects_the_null_literal() {
    // Required Arguments: the value "must not be the {null} literal"; the literal is also
    // not a value of the non-null argument type.
    assert_eq!(
        errors(SPEC_SCHEMA, "{ dog @skip(if: null) { name } }"),
        [
            "the required argument `@skip(if:)` is not provided",
            "expected value of type Boolean!, found null",
        ]
    );
    assert_valid(SPEC_SCHEMA, "{ dog @skip(if: false) { name } }");
}

#[test]
fn float_literals_without_a_finite_value_are_rejected() {
    let oversized_int = format!("1{}", "0".repeat(400));
    let negative_oversized_int = format!("-{oversized_int}");
    for literal in ["1e400", "-1e400", &oversized_int, &negative_oversized_int] {
        assert_eq!(
            errors(SCHEMA, &format!("{{ f(float: {literal}) }}")),
            ["float cannot represent non-finite 64-bit floating point value"],
            "{literal}"
        );
    }
    let large_int = format!("1{}", "0".repeat(300));
    for literal in ["1.7976931348623157e308", &large_int] {
        assert_valid(SCHEMA, &format!("{{ f(float: {literal}) }}"));
    }
}

#[test]
fn object_literals_are_rejected_in_built_in_scalar_and_enum_positions() {
    for (argument, ty) in [
        ("int", "Int"),
        ("float", "Float"),
        ("string", "String"),
        ("boolean", "Boolean"),
        ("id", "ID"),
        ("e", "E"),
    ] {
        assert_eq!(
            errors(SCHEMA, &format!("{{ f({argument}: {{ a: 1 }}) }}")),
            [format!(
                "expected value of type {ty}, found an input object"
            )]
        );
    }
}

#[test]
fn int_literals_outside_the_32_bit_range_and_booleans_are_rejected() {
    assert_eq!(
        errors(SCHEMA, "{ f(int: true) }"),
        ["expected value of type Int, found a boolean"]
    );
    for literal in ["2147483648", "-2147483649"] {
        assert_eq!(
            errors(SCHEMA, &format!("{{ f(int: {literal}) }}")),
            ["int cannot represent non 32-bit signed integer value"],
            "{literal}"
        );
    }
    assert_valid(SCHEMA, "{ a: f(int: 2147483647) b: f(int: -2147483648) }");
}

#[test]
fn shared_fragment_variables_are_checked_per_operation() {
    let fragment =
        "fragment isHouseTrainedFragment on Dog { isHouseTrained(atOtherHomes: $atOtherHomes) }";
    let one =
        "query houseTrainedQueryOne($atOtherHomes: Boolean) { dog { ...isHouseTrainedFragment } }";
    // Spec example `houseTrainedQueryTwoNotDefined`: only the second operation lacks the
    // definition, so exactly one error is reported.
    let not_defined = "query houseTrainedQueryTwoNotDefined { dog { ...isHouseTrainedFragment } }";
    assert_eq!(
        errors(SPEC_SCHEMA, &format!("{one} {not_defined} {fragment}")),
        ["variable `$atOtherHomes` is not defined"]
    );
    let two =
        "query houseTrainedQueryTwo($atOtherHomes: Boolean) { dog { ...isHouseTrainedFragment } }";
    assert_valid(SPEC_SCHEMA, &format!("{one} {two} {fragment}"));
    // Spec example `queryWithExtraVar`: only the second operation defines `$extra`.
    let extra = "query queryWithExtraVar($atOtherHomes: Boolean, $extra: Int) { dog { ...isHouseTrainedFragment } }";
    assert_eq!(
        errors(SPEC_SCHEMA, &format!("{one} {extra} {fragment}")),
        ["unused variable: `$extra`"]
    );
}

#[test]
fn variables_reached_through_nested_fragments_must_be_defined_and_used() {
    let fragments = "fragment outerHouseTrainedFragment on Dog { ...isHouseTrainedFragment } \
        fragment isHouseTrainedFragment on Dog { isHouseTrained(atOtherHomes: $atOtherHomes) }";
    // Spec example `variableIsNotDefinedUsedInNestedFragment`.
    assert_eq!(
        errors(
            SPEC_SCHEMA,
            &format!("query variableIsNotDefinedUsedInNestedFragment {{ dog {{ ...outerHouseTrainedFragment }} }} {fragments}"),
        ),
        ["variable `$atOtherHomes` is not defined"]
    );
    assert_valid(
        SPEC_SCHEMA,
        &format!("query($atOtherHomes: Boolean) {{ dog {{ ...outerHouseTrainedFragment }} }} {fragments}"),
    );
    // Spec example `variableNotUsedWithinFragment`.
    assert_eq!(
        errors(
            SPEC_SCHEMA,
            "query variableNotUsedWithinFragment($atOtherHomes: Boolean) { dog { ...isHouseTrainedWithoutVariableFragment } } \
             fragment isHouseTrainedWithoutVariableFragment on Dog { isHouseTrained }",
        ),
        ["unused variable: `$atOtherHomes`"]
    );
}

#[test]
fn directive_argument_variables_must_have_an_allowed_type() {
    for ty in ["Int", "Boolean"] {
        assert_eq!(
            errors(
                SPEC_SCHEMA,
                &format!("query($v: {ty}) {{ dog @skip(if: $v) {{ name }} }}")
            ),
            [format!(
                "variable `$v` of type `{ty}` cannot be used where `Boolean!` is expected in `if`"
            )]
        );
    }
    assert_valid(
        SPEC_SCHEMA,
        "query($v: Boolean!) { dog @skip(if: $v) { name } }",
    );
    assert_valid(
        SPEC_SCHEMA,
        "query($v: Boolean = true) { dog @skip(if: $v) { name } }",
    );
}

#[test]
fn interface_selects_only_its_own_fields() {
    // Spec examples `interfaceFieldSelection` and `definedOnImplementersButNotInterface`.
    assert_valid(
        SPEC_SCHEMA,
        "{ dog { ...interfaceFieldSelection } } fragment interfaceFieldSelection on Pet { name }",
    );
    assert_eq!(
        errors(
            SPEC_SCHEMA,
            "{ dog { ...definedOnImplementersButNotInterface } } \
             fragment definedOnImplementersButNotInterface on Pet { nickname }",
        ),
        ["type `Pet` does not have a field `nickname`"]
    );
}

#[test]
fn union_selects_only_typename_directly() {
    // Spec examples `inDirectFieldSelectionOnUnion` and `directFieldSelectionOnUnion`;
    // `name` is defined by every member and is still rejected.
    assert_valid(
        SPEC_SCHEMA,
        "{ dog { ...inDirectFieldSelectionOnUnion } } \
         fragment inDirectFieldSelectionOnUnion on CatOrDog { \
           __typename ... on Pet { name } ... on Dog { barkVolume } \
         }",
    );
    assert_eq!(
        errors(
            SPEC_SCHEMA,
            "{ dog { ...directFieldSelectionOnUnion } } \
             fragment directFieldSelectionOnUnion on CatOrDog { directField name }",
        ),
        [
            "type `CatOrDog` does not have a field `directField`",
            "type `CatOrDog` does not have a field `name`",
        ]
    );
}

#[test]
fn subscription_root_rejects_schema_introspection_fields() {
    for (field, selection) in [
        ("__schema", "__schema { queryType { name } }"),
        ("__type", r#"__type(name: "Query") { name }"#),
    ] {
        assert_eq!(
            errors(SCHEMA, &format!("subscription {{ {selection} }}")),
            [format!(
                "type `Subscription` does not have a field `{field}`"
            )]
        );
    }
    assert_valid(SCHEMA, "subscription { t }");
}

#[test]
fn executable_directive_arguments_are_unique() {
    assert_eq!(
        errors(SPEC_SCHEMA, "{ dog @skip(if: true, if: false) { name } }"),
        ["the argument `if` is provided multiple times"]
    );
}

#[test]
fn union_fragments_spread_only_where_a_type_is_shared() {
    let fragment = "fragment catOrDogFragment on CatOrDog { __typename }";
    for (scope, rejected) in [
        // A union fragment in an object scope that is not a member.
        ("dog { owner {", "Human"),
        // Union into union, and union into interface, with no common object type.
        ("dog { owner { ... on HumanOrAlien {", "HumanOrAlien"),
        ("dog { owner { ... on Sentient {", "Sentient"),
    ] {
        let closing = "}".repeat(scope.matches('{').count());
        let document = format!(
            "{{ {scope} ...catOrDogFragment ... on CatOrDog {{ __typename }} {closing} }} {fragment}"
        );
        assert_eq!(
            errors(SPEC_SCHEMA, &document),
            [
                format!("fragment `catOrDogFragment` with type condition `CatOrDog` cannot be applied to `{rejected}`"),
                format!("inline fragment with type condition `CatOrDog` cannot be applied to `{rejected}`"),
            ],
            "{document}"
        );
    }
    for scope in ["dog {", "dog { ... on DogOrHuman {", "dog { owner { pets {"] {
        let closing = "}".repeat(scope.matches('{').count());
        let document = format!(
            "{{ {scope} ...catOrDogFragment ... on CatOrDog {{ __typename }} {closing} }} {fragment}"
        );
        assert_valid(SPEC_SCHEMA, &document);
    }
}

#[test]
fn fragment_type_conditions_reject_enum_and_input_object_types() {
    for ty in ["DogCommand", "FindDogInput"] {
        let named = errors(
            SPEC_SCHEMA,
            &format!("{{ dog {{ ...f }} }} fragment f on {ty} {{ __typename }}"),
        );
        assert!(
            named.contains(
                &"fragment `f` must have a composite type in its type condition".to_owned()
            ),
            "{ty}: {named:#?}"
        );
        let inline = errors(
            SPEC_SCHEMA,
            &format!("{{ dog {{ ... on {ty} {{ __typename }} }} }}"),
        );
        assert!(
            inline.contains(
                &"inline fragment must have a composite type in its type condition".to_owned()
            ),
            "{ty}: {inline:#?}"
        );
    }
}

#[test]
fn non_repeatable_directives_are_unique_at_every_executable_location() {
    let duplicated = "non-repeatable directive unique can only be used once per location";
    for document in [
        "query Q @unique @unique { f }",
        "query Q($v: Int @unique @unique) { f(int: $v) }",
        "{ ...F @unique @unique } fragment F on Query { f }",
        "{ ... @unique @unique { f } }",
        "{ ...F } fragment F on Query @unique @unique { f }",
    ] {
        assert_eq!(errors(SCHEMA, document), [duplicated], "{document}");
        assert_valid(SCHEMA, &document.replace("@unique", "@repeated"));
    }
}

#[test]
fn interface_fragment_without_possible_types_cannot_spread_into_its_interface() {
    // Fragment Spread Is Possible: the prose says an interface fragment can always be
    // spread into an interface it implements, but the formal specification requires a
    // common possible type. Reed follows the formal specification (issue #123).
    let schema = "type Query { node: Node } \
        interface Node { id: ID } \
        interface Resource implements Node { id: ID url: String } \
        type Other implements Node { id: ID }";
    let document = "{ node { ...F } } fragment F on Resource { url }";
    assert_eq!(
        errors(schema, document),
        ["fragment `F` with type condition `Resource` cannot be applied to `Node`"]
    );
    let with_implementation =
        format!("{schema} type Page implements Node & Resource {{ id: ID url: String }}");
    assert_valid(&with_implementation, document);
}
