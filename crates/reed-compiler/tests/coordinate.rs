//! Schema coordinate parsing and resolution, as specified in
//! <https://spec.graphql.org/September2026/#sec-Schema-Coordinates>.

use reed_compiler::coord;
use reed_compiler::coordinate::DirectiveArgumentCoordinate;
use reed_compiler::coordinate::DirectiveCoordinate;
use reed_compiler::coordinate::FieldArgumentCoordinate;
use reed_compiler::coordinate::SchemaCoordinate;
use reed_compiler::coordinate::SchemaCoordinateLookup;
use reed_compiler::coordinate::SchemaCoordinateParseError;
use reed_compiler::coordinate::SchemaLookupError;
use reed_compiler::coordinate::TypeAttributeCoordinate;
use reed_compiler::coordinate::TypeAttributeLookup;
use reed_compiler::coordinate::TypeCoordinate;
use reed_compiler::name;
use reed_compiler::schema::ExtendedType;
use reed_compiler::Schema;

/// The example schema from the specification, extended with an interface, a union,
/// and a custom scalar to cover every kind of named type.
const SDL: &str = r#"
type Query {
  searchBusiness(criteria: SearchCriteria!): [Business]
  node(id: ID!): Node
  result: SearchResult
  rating: Rating
}

input SearchCriteria {
  name: String
  filter: SearchFilter
}

enum SearchFilter {
  OPEN_NOW
  DELIVERS_TAKEOUT
  VEGETARIAN_MENU
}

interface Node {
  id: ID
  related(first: Int): [Node]
}

type Business implements Node {
  id: ID
  related(first: Int): [Node]
  name: String
  email: String @private(scope: "loggedIn")
}

union SearchResult = Business

scalar Rating

directive @private(scope: String!) on FIELD_DEFINITION
"#;

fn schema() -> Schema {
    Schema::parse_and_validate(SDL, "schema.graphql")
        .unwrap()
        .into_inner()
}

fn parse(input: &str) -> SchemaCoordinate {
    input
        .parse()
        .unwrap_or_else(|err| panic!("`{input}` should parse: {err}"))
}

#[test]
fn parses_each_coordinate_form() {
    let cases: [(&str, SchemaCoordinate); 5] = [
        ("Business", coord!(Business).into()),
        ("Business.name", coord!(Business.name).into()),
        (
            "Query.searchBusiness(criteria:)",
            coord!(Query.searchBusiness(criteria:)).into(),
        ),
        ("@private", coord!(@private).into()),
        ("@private(scope:)", coord!(@private(scope:)).into()),
    ];
    for (input, expected) in cases {
        let parsed = parse(input);
        assert_eq!(parsed, expected, "{input}");
        assert_eq!(parsed.to_string(), input);
    }

    assert_eq!(
        parse("SearchFilter.OPEN_NOW"),
        SchemaCoordinate::TypeAttribute(TypeAttributeCoordinate {
            ty: name!("SearchFilter"),
            attribute: name!("OPEN_NOW"),
        })
    );
}

#[test]
fn each_form_parses_with_its_own_type() {
    assert_eq!(
        "Business".parse::<TypeCoordinate>().unwrap(),
        coord!(Business)
    );
    assert_eq!(
        "Business.name".parse::<TypeAttributeCoordinate>().unwrap(),
        coord!(Business.name)
    );
    assert_eq!(
        "Query.searchBusiness(criteria:)"
            .parse::<FieldArgumentCoordinate>()
            .unwrap(),
        coord!(Query.searchBusiness(criteria:))
    );
    assert_eq!(
        "@private".parse::<DirectiveCoordinate>().unwrap(),
        coord!(@private)
    );
    assert_eq!(
        "@private(scope:)"
            .parse::<DirectiveArgumentCoordinate>()
            .unwrap(),
        coord!(@private(scope:))
    );
}

#[test]
fn each_form_rejects_malformed_syntax() {
    assert!(matches!(
        "Business".parse::<TypeAttributeCoordinate>(),
        Err(SchemaCoordinateParseError::InvalidFormat)
    ));
    assert!(matches!(
        "Business.name".parse::<FieldArgumentCoordinate>(),
        Err(SchemaCoordinateParseError::InvalidFormat)
    ));
    assert!(matches!(
        "private".parse::<DirectiveCoordinate>(),
        Err(SchemaCoordinateParseError::InvalidFormat)
    ));
    assert!(matches!(
        "@private".parse::<DirectiveArgumentCoordinate>(),
        Err(SchemaCoordinateParseError::InvalidFormat)
    ));
    for input in ["Query.searchBusiness(criteria:)x", "@private(scope:)x"] {
        assert!(
            input.parse::<SchemaCoordinate>().is_err(),
            "`{input}` should be rejected"
        );
    }
    assert!(matches!(
        "Business.name".parse::<TypeCoordinate>(),
        Err(SchemaCoordinateParseError::InvalidName(_))
    ));
}

#[test]
fn rejects_ignored_tokens_inside_a_coordinate() {
    for input in [
        " Business",
        "Business ",
        "Business .name",
        "Business. name",
        "Business,",
        "Query.searchBusiness (criteria:)",
        "Query.searchBusiness( criteria:)",
        "Query.searchBusiness(criteria :)",
        "Query.searchBusiness(criteria: )",
        "@ private",
        "@private (scope:)",
        "@private(scope :)",
        "@private(scope: )",
        "Business#comment",
    ] {
        assert!(
            input.parse::<SchemaCoordinate>().is_err(),
            "`{input}` should be rejected"
        );
    }
}

#[test]
fn resolves_each_kind_of_schema_element() {
    let schema = schema();

    let Ok(Some(SchemaCoordinateLookup::Type(ExtendedType::Object(business)))) =
        parse("Business").lookup(&schema)
    else {
        panic!("`Business` should resolve to an object type");
    };
    assert_eq!(business.name, "Business");

    let Ok(Some(SchemaCoordinateLookup::Field(field))) = parse("Business.name").lookup(&schema)
    else {
        panic!("`Business.name` should resolve to a field");
    };
    assert_eq!(field.name, "name");
    assert_eq!(field.ty.to_string(), "String");

    let Ok(Some(SchemaCoordinateLookup::Field(field))) = parse("Node.related").lookup(&schema)
    else {
        panic!("`Node.related` should resolve to an interface field");
    };
    assert_eq!(field.name, "related");
    assert_eq!(field.ty.to_string(), "[Node]");

    let Ok(Some(SchemaCoordinateLookup::InputField(input_field))) =
        parse("SearchCriteria.filter").lookup(&schema)
    else {
        panic!("`SearchCriteria.filter` should resolve to an input field");
    };
    assert_eq!(input_field.name, "filter");
    assert_eq!(input_field.ty.to_string(), "SearchFilter");

    let Ok(Some(SchemaCoordinateLookup::EnumValue(value))) =
        parse("SearchFilter.OPEN_NOW").lookup(&schema)
    else {
        panic!("`SearchFilter.OPEN_NOW` should resolve to an enum value");
    };
    assert_eq!(value.value, "OPEN_NOW");

    let Ok(Some(SchemaCoordinateLookup::Argument(argument))) =
        parse("Query.searchBusiness(criteria:)").lookup(&schema)
    else {
        panic!("`Query.searchBusiness(criteria:)` should resolve to an argument");
    };
    assert_eq!(argument.name, "criteria");
    assert_eq!(argument.ty.to_string(), "SearchCriteria!");

    let Ok(Some(SchemaCoordinateLookup::Argument(argument))) =
        parse("Node.related(first:)").lookup(&schema)
    else {
        panic!("`Node.related(first:)` should resolve to an argument");
    };
    assert_eq!(argument.name, "first");
    assert_eq!(argument.ty.to_string(), "Int");

    let Ok(Some(SchemaCoordinateLookup::Directive(directive))) = parse("@private").lookup(&schema)
    else {
        panic!("`@private` should resolve to a directive");
    };
    assert_eq!(directive.name, "private");

    let Ok(Some(SchemaCoordinateLookup::Argument(argument))) =
        parse("@private(scope:)").lookup(&schema)
    else {
        panic!("`@private(scope:)` should resolve to a directive argument");
    };
    assert_eq!(argument.name, "scope");
    assert_eq!(argument.ty.to_string(), "String!");
}

#[test]
fn resolves_built_in_schema_elements() {
    let schema = schema();

    let Ok(Some(SchemaCoordinateLookup::Type(ExtendedType::Scalar(string)))) =
        parse("String").lookup(&schema)
    else {
        panic!("`String` should resolve to a scalar type");
    };
    assert_eq!(string.name, "String");

    let Ok(Some(SchemaCoordinateLookup::Argument(reason))) =
        parse("@deprecated(reason:)").lookup(&schema)
    else {
        panic!("`@deprecated(reason:)` should resolve to a directive argument");
    };
    assert_eq!(reason.name, "reason");
    assert_eq!(reason.ty.to_string(), "String!");
}

#[test]
fn typed_lookups_resolve_their_element_kind() {
    let schema = schema();

    assert_eq!(coord!(Business).lookup(&schema).unwrap().name(), "Business");
    assert!(matches!(
        coord!(Business.email).lookup(&schema),
        Ok(Some(TypeAttributeLookup::Field(field))) if field.name == "email"
    ));
    assert!(matches!(
        coord!(SearchCriteria.name).lookup(&schema),
        Ok(Some(TypeAttributeLookup::InputField(field))) if field.name == "name"
    ));
    assert!(matches!(
        coord!(SearchFilter.VEGETARIAN_MENU).lookup(&schema),
        Ok(Some(TypeAttributeLookup::EnumValue(value))) if value.value == "VEGETARIAN_MENU"
    ));

    assert_eq!(
        coord!(Business.email)
            .lookup_field(&schema)
            .unwrap()
            .unwrap()
            .name,
        "email"
    );
    assert_eq!(
        coord!(Node.id).lookup_field(&schema).unwrap().unwrap().name,
        "id"
    );
    assert_eq!(
        coord!(SearchCriteria.name)
            .lookup_input_field(&schema)
            .unwrap()
            .unwrap()
            .name,
        "name"
    );
    assert_eq!(
        coord!(SearchFilter.OPEN_NOW)
            .lookup_enum_value(&schema)
            .unwrap()
            .unwrap()
            .value,
        "OPEN_NOW"
    );
    assert_eq!(
        coord!(Query.node(id:))
            .lookup(&schema)
            .unwrap()
            .unwrap()
            .name,
        "id"
    );
    assert_eq!(coord!(@private).lookup(&schema).unwrap().name, "private");
    assert_eq!(
        coord!(@private(scope:))
            .lookup(&schema)
            .unwrap()
            .unwrap()
            .name,
        "scope"
    );
}

/// The specification raises an error when a non-leaf part of a coordinate is missing
/// or is the wrong kind of element.
#[test]
fn reports_missing_or_wrong_kind_containing_element() {
    let schema = schema();

    let coordinate = parse("Missing.name");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::MissingType(ty)) if ty == "Missing"
    ));
    let coordinate = parse("Missing.field(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::MissingType(ty)) if ty == "Missing"
    ));
    let coordinate = parse("@missing(arg:)");
    let err = coordinate
        .lookup(&schema)
        .expect_err("`@missing(arg:)` must fail because `@missing` does not exist");
    assert!(matches!(
        err,
        SchemaLookupError::MissingDirective(directive) if directive == "missing"
    ));
    assert_eq!(err.to_string(), "directive `@missing` does not exist");

    // Member coordinates require an enum, input object, object, or interface type.
    let coordinate = parse("SearchResult.id");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Union(union_)))
            if union_.name == "SearchResult"
    ));
    let coordinate = parse("Rating.value");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Scalar(scalar)))
            if scalar.name == "Rating"
    ));

    // Argument coordinates require an existing object or interface field.
    let coordinate = parse("Business.missing(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::MissingAttribute(field)) if field == "missing"
    ));
    let coordinate = parse("Node.missing(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::MissingAttribute(field)) if field == "missing"
    ));
    let coordinate = parse("SearchCriteria.name(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::InputObject(ty)))
            if ty.name == "SearchCriteria"
    ));
    let coordinate = parse("SearchCriteria.missing(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::InputObject(ty)))
            if ty.name == "SearchCriteria"
    ));
    let coordinate = parse("SearchFilter.OPEN_NOW(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Enum(ty)))
            if ty.name == "SearchFilter"
    ));
    let coordinate = parse("SearchFilter.MISSING(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Enum(ty)))
            if ty.name == "SearchFilter"
    ));
    let coordinate = parse("SearchResult.id(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Union(_)))
    ));
    let coordinate = parse("Rating.value(arg:)");
    assert!(matches!(
        coordinate.lookup(&schema),
        Err(SchemaLookupError::InvalidType(ExtendedType::Scalar(_)))
    ));
}

#[test]
fn typed_lookups_reject_the_wrong_kind_of_type() {
    let schema = schema();

    for coordinate in [coord!(SearchCriteria.name), coord!(SearchFilter.OPEN_NOW)] {
        assert!(
            matches!(
                coordinate.lookup_field(&schema),
                Err(SchemaLookupError::InvalidType(ty)) if ty.name() == &coordinate.ty
            ),
            "{coordinate}"
        );
    }
    for coordinate in [coord!(Business.name), coord!(SearchFilter.OPEN_NOW)] {
        assert!(
            matches!(
                coordinate.lookup_input_field(&schema),
                Err(SchemaLookupError::InvalidType(ty)) if ty.name() == &coordinate.ty
            ),
            "{coordinate}"
        );
    }
    for coordinate in [coord!(Business.name), coord!(SearchCriteria.name)] {
        assert!(
            matches!(
                coordinate.lookup_enum_value(&schema),
                Err(SchemaLookupError::InvalidType(ty)) if ty.name() == &coordinate.ty
            ),
            "{coordinate}"
        );
    }

    let missing = coord!(Missing.name);
    assert!(matches!(
        missing.lookup_field(&schema),
        Err(SchemaLookupError::MissingType(ty)) if ty == "Missing"
    ));
    assert!(matches!(
        missing.lookup_input_field(&schema),
        Err(SchemaLookupError::MissingType(ty)) if ty == "Missing"
    ));
    assert!(matches!(
        missing.lookup_enum_value(&schema),
        Err(SchemaLookupError::MissingType(ty)) if ty == "Missing"
    ));
}

/// A missing leaf element yields no value without raising an error.
#[test]
fn missing_leaf_element_yields_no_value() {
    let schema = schema();

    for input in [
        "Missing",
        "Business.missing",
        "Node.missing",
        "SearchCriteria.missing",
        "SearchFilter.MISSING",
        "Query.searchBusiness(missing:)",
        "Node.related(missing:)",
        "@missing",
        "@private(missing:)",
    ] {
        assert!(
            matches!(parse(input).lookup(&schema), Ok(None)),
            "`{input}` should yield no value without raising an error"
        );
    }
    assert!(coord!(Missing).lookup(&schema).is_none());
    assert!(coord!(@missing).lookup(&schema).is_none());
    assert!(matches!(coord!(Business.missing).lookup(&schema), Ok(None)));
    assert!(matches!(
        coord!(Business.missing).lookup_field(&schema),
        Ok(None)
    ));
    assert!(matches!(
        coord!(Node.missing).lookup_field(&schema),
        Ok(None)
    ));
    assert!(matches!(
        coord!(SearchCriteria.missing).lookup_input_field(&schema),
        Ok(None)
    ));
    assert!(matches!(
        coord!(SearchFilter.MISSING).lookup_enum_value(&schema),
        Ok(None)
    ));
    assert!(matches!(
        coord!(Query.searchBusiness(missing:)).lookup(&schema),
        Ok(None)
    ));
    assert!(matches!(
        coord!(@private(missing:)).lookup(&schema),
        Ok(None)
    ));
}
