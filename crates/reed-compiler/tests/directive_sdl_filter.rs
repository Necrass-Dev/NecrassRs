use reed_compiler::Schema;

#[test]
fn serialize_without_directives_strips_definitions_and_applications_but_keeps_others() {
    let sdl = r#"
directive @batch(maxSize: Int = 50) on FIELD_DEFINITION
directive @hasRole(role: String!) on FIELD_DEFINITION | OBJECT
directive @internal on INPUT_FIELD_DEFINITION | ARGUMENT_DEFINITION | ENUM_VALUE

enum Role {
  ADMIN @internal
  USER
}

input Filter {
  name: String @internal
}

type User @hasRole(role: "USER") {
  id: ID!
  posts(filter: Filter @internal): [String!]! @batch(maxSize: 100) @hasRole(role: "ADMIN")
  legacy: String @deprecated(reason: "old")
}

type Query {
  user: User @batch @hasRole(role: "USER")
}
"#;
    let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
    let filtered = schema.to_sdl_without_directives(&["batch", "internal"]);

    assert!(!filtered.contains("directive @batch"));
    assert!(!filtered.contains("@batch"));
    assert!(!filtered.contains("directive @internal"));
    assert!(!filtered.contains("@internal"));

    assert!(filtered.contains("directive @hasRole"));
    assert!(filtered.contains("@hasRole(role: \"ADMIN\")"));
    assert!(filtered.contains("@hasRole(role: \"USER\")"));
    assert!(filtered.contains("@deprecated(reason: \"old\")"));

    // Filtered SDL must remain valid GraphQL.
    let reparsed = Schema::parse_and_validate(&filtered, "filtered.graphql").unwrap();
    assert!(!reparsed.directive_definitions.contains_key("batch"));
    assert!(!reparsed.directive_definitions.contains_key("internal"));
    assert!(reparsed.directive_definitions.contains_key("hasRole"));

    // Empty stripped list keeps the full SDL intact.
    let unchanged = schema.to_sdl_without_directives(&[]);
    assert!(unchanged.contains("directive @batch"));
    assert!(unchanged.contains("directive @internal"));
}

#[test]
fn serialize_without_directives_strips_schema_and_interface_directives() {
    let sdl = r#"
directive @meta on SCHEMA | INTERFACE | OBJECT | SCALAR | UNION
schema @meta { query: Query }
scalar Custom @meta
interface Node @meta { id: ID! }
type User implements Node @meta { id: ID! }
union Entity @meta = User
type Query { user: User, entity: Entity, custom: Custom }
"#;
    let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
    let filtered = schema.to_sdl_without_directives(&["meta"]);
    assert!(!filtered.contains("@meta"));
    Schema::parse_and_validate(&filtered, "filtered.graphql").unwrap();
}
