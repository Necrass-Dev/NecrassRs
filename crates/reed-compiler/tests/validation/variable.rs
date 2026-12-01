use reed_compiler::ast;
use reed_compiler::ast::Value;
use reed_compiler::name;
use reed_compiler::parser::Parser;
use reed_compiler::schema::ExtendedType;
use reed_compiler::Node;

#[test]
fn it_raises_undefined_variable_in_query_error() {
    let input = r#"
query ExampleQuery {
  topProducts(first: $undefinedVariable) {
    name
  }

  me {
    ... on User {
      id
      name
      profilePic(size: $dimensions)
      status
    }
  }
}

type Query {
  topProducts(first: Int): Products
  me: User
}

type User {
    id: ID
    name: String
    profilePic(size: Int): String
    status(membership: String): String
}

type Products {
  weight: Float
  size: Int
  name: String
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains("variable `$undefinedVariable` is not defined"),
        "{errors}"
    );
    assert!(
        errors.contains("variable `$dimensions` is not defined"),
        "{errors}"
    );
}

#[test]
fn it_raises_unused_variable_in_query_error() {
    let input = r#"
query ExampleQuery($unusedVariable: Int) {
  topProducts {
    name
  }
  ... multipleSubscriptions
}

type Query {
  topProducts(first: Int): Product,
}

type Product {
  name: String
  price(setPrice: Int): Int
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains("unused variable: `$unusedVariable`"),
        "{errors}"
    );
}

#[test]
fn it_raises_undefined_variable_in_query_in_fragments_error() {
    let input = r#"
query ExampleQuery {
  topProducts {
    name
  }

  me {
    ... on User {
      id
      name
      status(membership: $goldStatus)
    }
  }

  ... fragmentOne
}

fragment fragmentOne on Query {
    profilePic(size: $dimensions)
}

type Query {
  topProducts: Product
  profilePic(size: Int): String
  me: User
}

type User {
    id: ID
    name: String
    status(membership: String): String
}

type Product {
  name: String
  price(setPrice: Int): Int
}
"#;

    let errors = Parser::new()
        .parse_mixed_validate(input, "schema.graphql")
        .unwrap_err()
        .to_string();
    assert!(
        errors.contains("variable `$goldStatus` is not defined"),
        "{errors}"
    );
    assert!(
        errors.contains("variable `$dimensions` is not defined"),
        "{errors}"
    );
}

/// reed-parser already emits parse errors for variable syntax in const context,
/// but it is still possible to mutate Rust data structures to create `Value::Variable(x)`
/// that should be validation errors.
///
/// Here we parse a document that uses a string value `"x"` in all places a const value can show up
/// then programatically replace them with `$x` variable usage.
/// We expect the original document to be valid, and the modified documents to have
/// as many validation errors as occurrences of `"x"` strings in the original.
#[test]
fn variables_in_const_contexts() {
    let input = r#"
        directive @dir(
            arg: InputObj = {x: ["x"]} @dir2(arg: "x")
        ) repeatable on
            | QUERY
            | MUTATION
            | SUBSCRIPTION
            | FIELD
            | FRAGMENT_DEFINITION
            | FRAGMENT_SPREAD
            | INLINE_FRAGMENT
            | VARIABLE_DEFINITION
            | SCHEMA
            | SCALAR
            | OBJECT
            | FIELD_DEFINITION
            | ARGUMENT_DEFINITION
            | INTERFACE
            | UNION
            | ENUM
            | ENUM_VALUE
            | INPUT_OBJECT
            | INPUT_FIELD_DEFINITION

        directive @dir2(
            arg: String
        ) repeatable on
            | ARGUMENT_DEFINITION
            | INPUT_OBJECT
            | INPUT_FIELD_DEFINITION

        schema @dir(arg: {x: ["x"]}) {
            query: Query
        }
        extend schema @dir(arg: {x: ["x"]})

        scalar S @dir(arg: {x: ["x"]})
        extend scalar S @dir(arg: {x: ["x"]})

        type Query implements Inter @dir(arg: {x: ["x"]}) {
            field(
                arg1: String
                arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            ): String @dir(arg: {x: ["x"]})
        }
        extend type Query @dir(arg: {x: ["x"]})

        interface Inter @dir(arg: {x: ["x"]}) {
            field(
                arg1: String
                arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            ): String @dir(arg: {x: ["x"]})
        }
        extend interface Inter @dir(arg: {x: ["x"]})

        union U @dir(arg: {x: ["x"]}) = Query
        extend union U @dir(arg: {x: ["x"]})

        enum Maybe @dir(arg: {x: ["x"]}) {
            YES @dir(arg: {x: ["x"]})
            NO @dir(arg: {x: ["x"]})
        }
        extend enum Maybe @dir(arg: {x: ["x"]})

        input InputObj @dir2(arg: "x") {
            x: [String] = ["x"] @dir2(arg: "x")
        }
        extend input InputObj @dir2(arg: "x")

        query(
            $x: String
            $y: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
        ) {
            field(arg1: $x, arg2: $y)
        }
    "#;
    fn mutate_dir_arg(directive: &mut Node<ast::Directive>) {
        mutate_input_obj_value(&mut directive.make_mut().arguments[0].make_mut().value)
    }

    fn mutate_input_obj_value(value: &mut Node<Value>) {
        let Value::Object(fields) = value.make_mut() else {
            panic!("expected object")
        };
        let Value::List(items) = fields[0].1.make_mut() else {
            panic!("expected list")
        };
        mutate_string_value(&mut items[0])
    }

    fn mutate_string_value(value: &mut Node<Value>) {
        *value.make_mut() = Value::Variable(name!(x))
    }

    let (schema, doc) = Parser::new()
        .parse_mixed_validate(input, "input.graphql")
        .unwrap();
    let mut doc = doc.into_inner();

    let operation = doc.operations.anonymous.as_mut().unwrap().make_mut();
    let variable_def = operation.variables[1].make_mut();
    mutate_input_obj_value(variable_def.default_value.as_mut().unwrap());
    mutate_dir_arg(&mut variable_def.directives[0]);

    assert!(
        !doc.to_string().contains("\"x\""),
        "Did not replace all string values with variables:\n{doc}",
    );
    let errors = doc.validate(&schema).unwrap_err().errors;
    let expected = expect_test::expect![[r#"
        Error: variable `$x` is not defined
            ╭─[ input.graphql:72:33 ]
            │
         72 │             $y: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                 ─┬─  
            │                                  ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:72:54 ]
            │
         72 │             $y: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                                      ─┬─  
            │                                                       ╰─── not found in this scope
        ────╯
    "#]];
    expected.assert_eq(&errors.to_string());
    let expected_executable_errors = 2;
    assert_eq!(errors.len(), expected_executable_errors);

    let mut schema = schema.into_inner();

    let dir_arg_def = schema.directive_definitions["dir"].make_mut().arguments[0].make_mut();
    let dir2 = dir_arg_def.directives[0].make_mut();
    mutate_input_obj_value(dir_arg_def.default_value.as_mut().unwrap());
    mutate_string_value(&mut dir2.arguments[0].make_mut().value);

    let def = schema.schema_definition.make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);

    let ExtendedType::Scalar(def) = &mut schema.types["S"] else {
        panic!("expected scalar")
    };
    let def = def.make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);

    let ExtendedType::Object(def) = &mut schema.types["Query"] else {
        panic!("expected object")
    };
    let def = def.make_mut();
    let field = def.fields[0].make_mut();
    let field_arg = field.arguments[1].make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);
    mutate_dir_arg(&mut field.directives[0]);
    mutate_dir_arg(&mut field_arg.directives[0]);
    mutate_input_obj_value(field_arg.default_value.as_mut().unwrap());

    let ExtendedType::Interface(def) = &mut schema.types["Inter"] else {
        panic!("expected interface")
    };
    let def = def.make_mut();
    let field = def.fields[0].make_mut();
    let field_arg = field.arguments[1].make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);
    mutate_dir_arg(&mut field.directives[0]);
    mutate_dir_arg(&mut field_arg.directives[0]);
    mutate_input_obj_value(field_arg.default_value.as_mut().unwrap());

    let ExtendedType::Union(def) = &mut schema.types["U"] else {
        panic!("expected union")
    };
    let def = def.make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);

    let ExtendedType::Enum(def) = &mut schema.types["Maybe"] else {
        panic!("expected enum")
    };
    let def = def.make_mut();
    mutate_dir_arg(&mut def.directives[0]);
    mutate_dir_arg(&mut def.directives[1]);
    mutate_dir_arg(&mut def.values["YES"].make_mut().directives[0]);
    mutate_dir_arg(&mut def.values["NO"].make_mut().directives[0]);

    let ExtendedType::InputObject(def) = &mut schema.types["InputObj"] else {
        panic!("expected input object")
    };
    let def = def.make_mut();
    let field = def.fields[0].make_mut();
    let Value::List(items) = field.default_value.as_mut().unwrap().make_mut() else {
        panic!("expected list")
    };
    mutate_string_value(&mut def.directives[0].make_mut().arguments[0].make_mut().value);
    mutate_string_value(&mut def.directives[1].make_mut().arguments[0].make_mut().value);
    mutate_string_value(&mut field.directives[0].make_mut().arguments[0].make_mut().value);
    mutate_string_value(&mut items[0]);

    assert!(
        !schema.to_string().contains("\"x\""),
        "Did not replace all string values with variables:\n{schema}",
    );
    let errors = schema.validate().unwrap_err().errors;
    let expected = expect_test::expect![[r#"
        Error: variable `$x` is not defined
           ╭─[ input.graphql:3:34 ]
           │
         3 │             arg: InputObj = {x: ["x"]} @dir2(arg: "x")
           │                                  ─┬─  
           │                                   ╰─── not found in this scope
        ───╯
        Error: variable `$x` is not defined
           ╭─[ input.graphql:3:51 ]
           │
         3 │             arg: InputObj = {x: ["x"]} @dir2(arg: "x")
           │                                                   ─┬─  
           │                                                    ╰─── not found in this scope
        ───╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:32:31 ]
            │
         32 │         schema @dir(arg: {x: ["x"]}) {
            │                               ─┬─  
            │                                ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:35:38 ]
            │
         35 │         extend schema @dir(arg: {x: ["x"]})
            │                                      ─┬─  
            │                                       ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:37:33 ]
            │
         37 │         scalar S @dir(arg: {x: ["x"]})
            │                                 ─┬─  
            │                                  ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:38:40 ]
            │
         38 │         extend scalar S @dir(arg: {x: ["x"]})
            │                                        ─┬─  
            │                                         ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:40:52 ]
            │
         40 │         type Query implements Inter @dir(arg: {x: ["x"]}) {
            │                                                    ─┬─  
            │                                                     ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:43:39 ]
            │
         43 │                 arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                       ─┬─  
            │                                        ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:43:60 ]
            │
         43 │                 arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                                            ─┬─  
            │                                                             ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:44:38 ]
            │
         44 │             ): String @dir(arg: {x: ["x"]})
            │                                      ─┬─  
            │                                       ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:46:42 ]
            │
         46 │         extend type Query @dir(arg: {x: ["x"]})
            │                                          ─┬─  
            │                                           ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:48:40 ]
            │
         48 │         interface Inter @dir(arg: {x: ["x"]}) {
            │                                        ─┬─  
            │                                         ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:51:39 ]
            │
         51 │                 arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                       ─┬─  
            │                                        ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:51:60 ]
            │
         51 │                 arg2: InputObj = {x: ["x"]} @dir(arg: {x: ["x"]})
            │                                                            ─┬─  
            │                                                             ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:52:38 ]
            │
         52 │             ): String @dir(arg: {x: ["x"]})
            │                                      ─┬─  
            │                                       ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:54:47 ]
            │
         54 │         extend interface Inter @dir(arg: {x: ["x"]})
            │                                               ─┬─  
            │                                                ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:56:32 ]
            │
         56 │         union U @dir(arg: {x: ["x"]}) = Query
            │                                ─┬─  
            │                                 ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:57:39 ]
            │
         57 │         extend union U @dir(arg: {x: ["x"]})
            │                                       ─┬─  
            │                                        ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:59:35 ]
            │
         59 │         enum Maybe @dir(arg: {x: ["x"]}) {
            │                                   ─┬─  
            │                                    ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:60:32 ]
            │
         60 │             YES @dir(arg: {x: ["x"]})
            │                                ─┬─  
            │                                 ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:61:31 ]
            │
         61 │             NO @dir(arg: {x: ["x"]})
            │                               ─┬─  
            │                                ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:63:42 ]
            │
         63 │         extend enum Maybe @dir(arg: {x: ["x"]})
            │                                          ─┬─  
            │                                           ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:65:35 ]
            │
         65 │         input InputObj @dir2(arg: "x") {
            │                                   ─┬─  
            │                                    ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:66:28 ]
            │
         66 │             x: [String] = ["x"] @dir2(arg: "x")
            │                            ─┬─  
            │                             ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:66:44 ]
            │
         66 │             x: [String] = ["x"] @dir2(arg: "x")
            │                                            ─┬─  
            │                                             ╰─── not found in this scope
        ────╯
        Error: variable `$x` is not defined
            ╭─[ input.graphql:68:42 ]
            │
         68 │         extend input InputObj @dir2(arg: "x")
            │                                          ─┬─  
            │                                           ╰─── not found in this scope
        ────╯
    "#]];
    expected.assert_eq(&errors.to_string());
    let expected_schema_errors = 26;
    assert_eq!(errors.len(), expected_schema_errors);

    assert_eq!(
        input.matches("\"x\"").count(),
        expected_schema_errors + expected_executable_errors
    )
}

fn variable_reference_validation_time(
    count: usize,
    document: impl Fn(usize) -> String,
    check: impl Fn(Result<(), Vec<String>>),
) -> std::time::Duration {
    let schema = reed_compiler::Schema::parse_and_validate(
        "type Query { hello(name: String!): String list(names: [String!]!): String }",
        "schema.graphql",
    )
    .unwrap();
    let source = document(count);
    let start = std::time::Instant::now();
    let result =
        reed_compiler::ExecutableDocument::parse_and_validate(&schema, source, "query.graphql")
            .map(|_| ())
            .map_err(|errors| {
                errors
                    .errors
                    .iter()
                    .map(|error| error.error.to_string())
                    .collect()
            });
    let elapsed = start.elapsed();
    check(result);
    elapsed
}

fn variable_definitions(count: usize) -> String {
    (0..count)
        .map(|index| format!("$v{index}: String!"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_linear_variable_reference_validation(
    document: impl Fn(usize) -> String,
    check: impl Fn(Result<(), Vec<String>>),
) {
    let small = variable_reference_validation_time(10_000, &document, &check);
    let large = variable_reference_validation_time(30_000, &document, &check);

    assert!(
        large < small * 5,
        "validating 3x more variable references took {large:?} versus {small:?}"
    );
}

#[test]
fn aliased_variable_references_validate_linearly() {
    assert_linear_variable_reference_validation(
        |count| {
            let fields = (0..count)
                .map(|index| format!("a{index}: hello(name: $v{})", count - 1 - index))
                .collect::<Vec<_>>()
                .join(" ");
            format!("query({}) {{ {fields} }}", variable_definitions(count))
        },
        |result| assert_eq!(result, Ok(())),
    );
}

#[test]
fn duplicate_argument_variable_references_validate_linearly() {
    assert_linear_variable_reference_validation(
        |count| {
            let arguments = (0..count)
                .map(|index| format!("name: $v{}", count - 1 - index))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "query({}) {{ hello({arguments}) }}",
                variable_definitions(count)
            )
        },
        |result| {
            let errors = result.unwrap_err();
            assert!(
                errors
                    .iter()
                    .any(|error| error == "the argument `name` is provided multiple times"),
                "missing duplicate argument error: {:?}",
                errors.first()
            );
        },
    );
}

#[test]
fn list_variable_references_validate_linearly() {
    assert_linear_variable_reference_validation(
        |count| {
            let items = (0..count)
                .map(|index| format!("$v{}", count - 1 - index))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "query({}) {{ list(names: [{items}]) }}",
                variable_definitions(count)
            )
        },
        |result| assert_eq!(result, Ok(())),
    );
}

/// A type built from `Int`, used to enumerate variable and location types.
#[derive(Clone, Copy)]
enum TestType {
    Named {
        non_null: bool,
    },
    List {
        non_null: bool,
        item: &'static TestType,
    },
}

impl TestType {
    fn non_null(self) -> bool {
        match self {
            TestType::Named { non_null } | TestType::List { non_null, .. } => non_null,
        }
    }

    fn nullable(self) -> Self {
        match self {
            TestType::Named { .. } => TestType::Named { non_null: false },
            TestType::List { item, .. } => TestType::List {
                non_null: false,
                item,
            },
        }
    }

    fn sdl(self) -> String {
        let (inner, non_null) = match self {
            TestType::Named { non_null } => ("Int".to_owned(), non_null),
            TestType::List { non_null, item } => (format!("[{}]", item.sdl()), non_null),
        };
        if non_null {
            format!("{inner}!")
        } else {
            inner
        }
    }
}

/// Every type with at most two list levels, each level nullable or non-null.
fn test_types() -> Vec<TestType> {
    const NAMED: [TestType; 2] = [
        TestType::Named { non_null: false },
        TestType::Named { non_null: true },
    ];
    const LISTS: [TestType; 4] = [
        TestType::List {
            non_null: false,
            item: &NAMED[0],
        },
        TestType::List {
            non_null: false,
            item: &NAMED[1],
        },
        TestType::List {
            non_null: true,
            item: &NAMED[0],
        },
        TestType::List {
            non_null: true,
            item: &NAMED[1],
        },
    ];
    let mut types = NAMED.to_vec();
    types.extend(LISTS);
    for non_null in [false, true] {
        for item in &LISTS {
            types.push(TestType::List { non_null, item });
        }
    }
    types
}

/// `AreTypesCompatible` from the GraphQL specification.
fn reference_are_types_compatible(variable: TestType, location: TestType) -> bool {
    if location.non_null() {
        if !variable.non_null() {
            return false;
        }
        return reference_are_types_compatible(variable.nullable(), location.nullable());
    }
    if variable.non_null() {
        return reference_are_types_compatible(variable.nullable(), location);
    }
    match (variable, location) {
        (TestType::List { item: variable, .. }, TestType::List { item: location, .. }) => {
            reference_are_types_compatible(*variable, *location)
        }
        (TestType::Named { .. }, TestType::Named { .. }) => true,
        _ => false,
    }
}

/// `IsVariableUsageAllowed` from the GraphQL specification.
fn reference_is_variable_usage_allowed(
    variable: TestType,
    has_non_null_variable_default: bool,
    location: TestType,
    has_location_default: bool,
) -> bool {
    if location.non_null() && !variable.non_null() {
        if !has_non_null_variable_default && !has_location_default {
            return false;
        }
        return reference_are_types_compatible(variable, location.nullable());
    }
    reference_are_types_compatible(variable, location)
}

#[test]
fn variable_usages_match_the_specification_in_every_position() {
    let types = test_types();
    let mut sdl = String::from("type Query {\n");
    let mut inputs = String::new();
    for (index, ty) in types.iter().enumerate() {
        let ty = ty.sdl();
        sdl.push_str(&format!(
            "  arg{index}(v: {ty}): Int\n  argDefault{index}(v: {ty} = 1): Int\n  item{index}(v: [{ty}]): Int\n  field{index}(v: Field{index}): Int\n  fieldDefault{index}(v: FieldDefault{index}): Int\n"
        ));
        inputs.push_str(&format!(
            "input Field{index} {{ f: {ty} }}\ninput FieldDefault{index} {{ f: {ty} = 1 }}\ndirective @field{index}(v: Field{index}) on FIELD\n"
        ));
    }
    sdl.push_str("}\n");
    sdl.push_str(&inputs);
    let schema = reed_compiler::Schema::parse_and_validate(sdl, "schema.graphql").unwrap();

    let mut mismatches = Vec::new();
    for variable in &types {
        // Default value suffix, and whether it is a non-null default.
        let mut defaults = vec![("", false), (" = 1", true)];
        if !variable.non_null() {
            defaults.push((" = null", false));
        }
        for (default, has_non_null_default) in defaults {
            for (index, location) in types.iter().enumerate() {
                let positions = [
                    (format!("arg{index}(v: $x)"), false),
                    (format!("argDefault{index}(v: $x)"), true),
                    (format!("item{index}(v: [$x])"), false),
                    (format!("field{index}(v: {{f: $x}})"), false),
                    (format!("fieldDefault{index}(v: {{f: $x}})"), true),
                    (format!("arg0 @field{index}(v: {{f: $x}})"), false),
                ];
                for (selection, has_location_default) in positions {
                    let query = format!("query($x: {}{default}) {{ {selection} }}", variable.sdl());
                    let expected = reference_is_variable_usage_allowed(
                        *variable,
                        has_non_null_default,
                        *location,
                        has_location_default,
                    );
                    let result = reed_compiler::ExecutableDocument::parse_and_validate(
                        &schema,
                        &query,
                        "query.graphql",
                    );
                    match result {
                        Ok(_) if expected => {}
                        Err(errors)
                            if !expected
                                && errors.errors.len() == 1
                                && errors.to_string().contains("cannot be used where") => {}
                        Ok(_) => mismatches.push(format!("accepted: {query}")),
                        Err(errors) => mismatches.push(format!("{query}\n{errors}")),
                    }
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn nested_variable_usage_reports_the_nearest_name_and_position_type() {
    let schema = reed_compiler::Schema::parse_and_validate(
        "input In { req: Int!, list: [Int!] } type Query { inp(v: In): Int, all(v: [In]): Int }",
        "schema.graphql",
    )
    .unwrap();
    for (query, message) in [
        (
            "query($x: [Int]) { inp(v: {req: $x}) }",
            "variable `$x` of type `[Int]` cannot be used where `Int!` is expected in `req`",
        ),
        (
            "query($x: Int) { inp(v: {req: 1, list: [$x]}) }",
            "variable `$x` of type `Int` cannot be used where `Int!` is expected in `list`",
        ),
        (
            "query($x: [Int!]) { all(v: [{req: 1, list: [$x]}]) }",
            "variable `$x` of type `[Int!]` cannot be used where `Int!` is expected in `list`",
        ),
    ] {
        let errors =
            reed_compiler::ExecutableDocument::parse_and_validate(&schema, query, "query.graphql")
                .unwrap_err();
        assert_eq!(errors.errors.len(), 1, "{query}\n{errors}");
        assert!(errors.to_string().contains(message), "{query}\n{errors}");
    }
}
