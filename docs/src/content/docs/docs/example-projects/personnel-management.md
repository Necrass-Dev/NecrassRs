---
title: Personnel Management System
description: Build a GraphQL personnel system with Objects, Interfaces, Unions, recursive relationships, Context, and partial errors.
---

This tutorial builds a personnel management system on top of the server workflow
introduced in the [Tutorial](/docs/tutorial/). Start with a concrete `Operator`
object, then generalize the API with `Person` and `Organization` interfaces. The
finished schema adds recursive relationships, heterogeneous search, request
Context, and nullable error propagation.

The example keeps its data deliberately small. It contains four operator records:
Necrass, Reed, Reed the Flame Shadow, and Amiya.

:::caution[Unofficial example data]
Names, setting details, and related example data in this tutorial are based on
the game Arknights. Rights associated with Arknights belong to Yostar,
Hypergryph, and their respective rights holders. This example data is not
covered by the MIT License that applies to NecrassRs software. This tutorial is
unofficial fan content and is not approved, sponsored, or affiliated with those
rights holders.
:::

The tutorial uses names and short factual relationships only. It does not copy
game text, character art, logos, dialogue, or profile descriptions.

## What you will build

The final API supports these operations:

- Look up one concrete `Operator` by codename.
- Browse personnel through the `Person` interface.
- Browse a company and a faction through the `Organization` interface.
- Follow relationships from one person to another.
- Search across operators and organizations through a Union.
- Return a field-level authorization error without discarding the rest of the
  operator record.

Each section follows the same workflow:

1. Change `schema/schema.graphql`.
2. Run `cargo build` to validate the SDL and synchronize resolver declarations.
3. Keep each generated declaration and normally replace only its new
   `unimplemented!()` body. A section explicitly shows the full declaration when
   its Context type must also change.
4. Run the server and execute the section's query.

The code in this guide was verified in a temporary Axum project created by the
current `necrassrs-cli` and compiled against the current NecrassRs checkout.

## Create a fresh application

Install the CLI as described in the [installation guide](/docs/installation/),
then create a new Axum application:

```sh
necrass init personnel-system --framework axum
cd personnel-system
cargo build
```

The initialized application already contains the Axum route, embedded schema,
dispatcher, and a scalar greeting resolver. The next section replaces that
schema and lets the ordinary Cargo build synchronize the new declarations.

## 1. Return a concrete Object

Begin with a direct Object result. Replace `schema/schema.graphql` with:

```graphql ins={1-8}
type Operator {
  id: ID!
  codename: String!
}

type Query {
  operator(codename: String!): Operator
}
```

Run the build:

```sh
cargo build
```

The old scalar resolver is removed and `src/resolvers.rs` receives a synchronized
`Operator` struct with stored `id` and `codename` fields, plus a single
`Query.operator` resolver stub. Because `Operator.id` and `Operator.codename`
take no arguments and return scalars, NecrassRs resolves them directly from the
parent struct without generating pass-through field resolvers.

Add an application-owned `key` field to `Operator` for later resolvers that need
the internal record key, and add the small in-memory data set (keep values read
by other resolvers in application-owned fields rather than stored fields, since
stored fields may hold `Stored::Unselected` or a placeholder when unselected):

```rust ins={3,7-28}
#[allow(non_camel_case_types, non_snake_case)]
pub struct Operator {
    key: &'static str,
    pub id: necrassrs::Id,
    pub codename: String,
}

const OPERATOR_IDS: [&str; 4] = [
    "necrass",
    "reed",
    "reed-the-flame-shadow",
    "amiya",
];

fn operator_name(id: &str) -> Option<&'static str> {
    match id {
        "necrass" => Some("Necrass"),
        "reed" => Some("Reed"),
        "reed-the-flame-shadow" => Some("Reed the Flame Shadow"),
        "amiya" => Some("Amiya"),
        _ => None,
    }
}

fn operator(id: &'static str) -> self::Operator {
    let name = operator_name(id).unwrap_or_default().to_owned();
    self::Operator {
        key: id,
        id: necrassrs::Id::from(id),
        codename: name,
    }
}
```

Keep the generated `Query.operator` resolver declaration and replace its body:

```rust ins={11-14}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::operator, C>
    for self::Query
{
    type Output = Option<self::Operator>;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Query::operator::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(OPERATOR_IDS
            .into_iter()
            .find(|id| operator_name(id) == Some(args.codename.as_str()))
            .map(operator))
    }
}
```

:::note[Why `resolve` instead of `operator`?]
Every resolver-backed field uses the same `Resolver<Field, Context>` contract,
including root fields, fields with arguments, and composite fields. Here,
`fields::Query::operator` identifies the GraphQL field and the associated
`Output` type connects it to `Option<Operator>`. The method is always named
`resolve` because the field name lives in the trait parameter. Each field
therefore has its own implementation block. The empty `QueryResolver`
implementation only identifies the Rust query root and Context; it does not
contain field methods.
:::

Format and run the application:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphql` and run:

```graphql
{
  operator(codename: "Necrass") {
    id
    codename
  }
}
```

The response contains a concrete Object with independently resolved fields:

```json
{
  "data": {
    "operator": {
      "id": "necrass",
      "codename": "Necrass"
    }
  }
}
```

No Interface is involved yet. `Query.operator` returns `Operator`, and selection
of `id` and `codename` reads the two synchronized fields directly from the
returned `Operator` struct.

## 2. Generalize personnel with an Interface

Now add a common contract for person-shaped records. Update the schema:

```graphql ins={1-4,6,8,14}
interface Person {
  id: ID!
  displayName: String!
}

type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
}

type Query {
  operator(codename: String!): Operator
  personnel: [Person!]!
}
```

After `cargo build`, the new root resolver has this generated output contract:

```rust
type Output = Vec<crate::generated::types::Person>;
```

`Person` is generated as a concrete enum over its implementing object types,
and `displayName` is added to `pub struct Operator` automatically. Update
`operator` to populate `displayName` and add helpers that wrap each `Operator`
in the `Person` variant:

```rust ins={1-17}
fn operator(id: &'static str) -> self::Operator {
    let name = operator_name(id).unwrap_or_default().to_owned();
    self::Operator {
        key: id,
        id: necrassrs::Id::from(id),
        displayName: name.clone(),
        codename: name,
    }
}

fn person(id: &'static str) -> crate::generated::types::Person {
    crate::generated::types::Person::Operator(operator(id))
}

fn personnel() -> Vec<crate::generated::types::Person> {
    OPERATOR_IDS.into_iter().map(person).collect()
}
```

Then implement the generated `Query.personnel` stub:

```rust ins={11}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::personnel, C>
    for self::Query
{
    type Output = Vec<crate::generated::types::Person>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::personnel::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(personnel())
    }
}
```

Stop the application from the previous section if it is still running, then
format and restart it:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphql`. Query common Interface fields
directly and use a fragment for the `Operator`-specific `codename` field:

```graphql
{
  personnel {
    __typename
    id
    displayName
    ... on Operator {
      codename
    }
  }
}
```

The list contains the four records and identifies their concrete type:

```json
{
  "data": {
    "personnel": [
      {
        "__typename": "Operator",
        "id": "necrass",
        "displayName": "Necrass",
        "codename": "Necrass"
      },
      { "__typename": "Operator", "id": "reed", "displayName": "Reed", "codename": "Reed" },
      {
        "__typename": "Operator",
        "id": "reed-the-flame-shadow",
        "displayName": "Reed the Flame Shadow",
        "codename": "Reed the Flame Shadow"
      },
      { "__typename": "Operator", "id": "amiya", "displayName": "Amiya", "codename": "Amiya" }
    ]
  }
}
```

This data set has one `Person` implementation, so the Interface does not yet
demonstrate a choice between object types. Its purpose here is to establish the
return contract used by organization membership and person-to-person
relationships. The next section introduces an Interface with two concrete
implementations.

## 3. Model organizations with multiple implementations

An operator may be associated with different kinds of organizations. Add an
`Organization` Interface, two concrete implementations, and the corresponding
fields:

```graphql ins={1-16}
interface Organization {
  id: ID!
  name: String!
}

type Company implements Organization {
  id: ID!
  name: String!
  personnel: [Person!]!
}

type Faction implements Organization {
  id: ID!
  name: String!
  members: [Person!]!
}
```

Add `affiliation` to `Operator`:

```graphql ins={5}
type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
}
```

Add an organization list to `Query`:

```graphql ins={4}
type Query {
  operator(codename: String!): Operator
  personnel: [Person!]!
  organizations: [Organization!]!
}
```

Run `cargo build`. NecrassRs creates `Company` and `Faction` structs with stored
`id` and `name` fields and uses a concrete generated enum for abstract results:

```rust
type Output = Vec<crate::generated::types::Organization>;
```

Add constructors for the two organization values and replace the bodies for
their two composite membership resolvers (`Company.personnel` and
`Faction.members`):

```rust
fn rhodes_island() -> self::Company {
    self::Company {
        id: necrassrs::Id::from("rhodes-island"),
        name: "Rhodes Island".to_owned(),
    }
}

fn dublinn() -> self::Faction {
    self::Faction {
        id: necrassrs::Id::from("dublinn"),
        name: "Dublinn".to_owned(),
    }
}
```

| Resolver            | Body                                          |
| ------------------- | --------------------------------------------- |
| `Company.personnel` | `Ok(personnel())`                             |
| `Faction.members`   | `Ok(vec![person("necrass"), person("reed")])` |

In the generated `Query.organizations` implementation, keep the declaration and
replace only the `unimplemented!()` body. The completed resolver selects the
concrete variants explicitly:

```rust ins={11-14}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::organizations, C>
    for self::Query
{
    type Output = Vec<crate::generated::types::Organization>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::organizations::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(vec![
            crate::generated::types::Organization::Company(rhodes_island()),
            crate::generated::types::Organization::Faction(dublinn()),
        ])
    }
}
```

Do the same for the generated `Operator.affiliation` implementation. The field
uses the same generated enum. This tutorial associates the Necrass record with
Dublinn and the other records with Rhodes Island:

```rust ins={11-19}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Operator::affiliation, C>
    for self::Operator
{
    type Output = Option<crate::generated::types::Organization>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Operator::affiliation::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let organization = match self.key {
            "necrass" => crate::generated::types::Organization::Faction(dublinn()),
            "reed" | "reed-the-flame-shadow" | "amiya" => {
                crate::generated::types::Organization::Company(rhodes_island())
            }
            _ => return Err(necrassrs::ResolverError::new("Unknown operator")),
        };

        Ok(Some(organization))
    }
}
```

Query fields shared by the Interface, then select fields specific to each
implementation:

```graphql
{
  organizations {
    __typename
    id
    name
    ... on Company {
      personnel {
        displayName
      }
    }
    ... on Faction {
      members {
        displayName
      }
    }
  }
}
```

The `__typename` field shows which generated enum variant was returned:

```json
{
  "data": {
    "organizations": [
      {
        "__typename": "Company",
        "id": "rhodes-island",
        "name": "Rhodes Island",
        "personnel": [
          { "displayName": "Necrass" },
          { "displayName": "Reed" },
          { "displayName": "Reed the Flame Shadow" },
          { "displayName": "Amiya" }
        ]
      },
      {
        "__typename": "Faction",
        "id": "dublinn",
        "name": "Dublinn",
        "members": [{ "displayName": "Necrass" }, { "displayName": "Reed" }]
      }
    ]
  }
}
```

## 4. Follow recursive person relationships

Relationships lead from one person record to another. Add an enum, a relationship
Object, and a non-null list on `Operator`:

```graphql ins={1-10}
enum RelationshipKind {
  SIBLING
  ALTERNATE_FORM
  COOPERATES_WITH
}

type PersonRelationship {
  kind: RelationshipKind!
  person: Person!
}
```

```graphql ins={6}
type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
}
```

After `cargo build`, `PersonRelationship` already has its stored `kind` field.
Add an application-owned `person_id` field for `PersonRelationship.person`:

```rust ins={4}
#[allow(non_camel_case_types, non_snake_case)]
pub struct PersonRelationship {
    pub kind: crate::generated::types::RelationshipKind,
    person_id: &'static str,
}
```

`Operator` and the existing `operator(id)` helper remain unchanged. The
relationship kind and related-person identifier belong to
`PersonRelationship`, not `Operator`.

The operator resolver returns finite relationship records. Recursive GraphQL
selection does not require a recursively sized Rust value because each edge stores
only the next person's identifier:

```rust ins={11-43}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Operator::relationships, C>
    for self::Operator
{
    type Output = Vec<self::PersonRelationship>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Operator::relationships::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        use crate::generated::types::RelationshipKind;
        let relationships = match self.key {
            "necrass" => vec![PersonRelationship {
                kind: RelationshipKind::SIBLING,
                person_id: "reed",
            }],
            "reed" => vec![
                PersonRelationship {
                    kind: RelationshipKind::SIBLING,
                    person_id: "necrass",
                },
                PersonRelationship {
                    kind: RelationshipKind::ALTERNATE_FORM,
                    person_id: "reed-the-flame-shadow",
                },
            ],
            "reed-the-flame-shadow" => vec![
                PersonRelationship {
                    kind: RelationshipKind::ALTERNATE_FORM,
                    person_id: "reed",
                },
                PersonRelationship {
                    kind: RelationshipKind::COOPERATES_WITH,
                    person_id: "amiya",
                },
            ],
            "amiya" => vec![PersonRelationship {
                kind: RelationshipKind::COOPERATES_WITH,
                person_id: "reed-the-flame-shadow",
            }],
            _ => return Err(necrassrs::ResolverError::new("Unknown operator")),
        };

        Ok(relationships)
    }
}
```

Return the related person through the `Person` Interface:

```rust ins={11}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::PersonRelationship::person, C>
    for self::PersonRelationship
{
    type Output = crate::generated::types::Person;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::PersonRelationship::person::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(person(self.person_id))
    }
}
```

The query can follow the graph for as many statically written levels as it needs:

```graphql
{
  operator(codename: "Necrass") {
    codename
    relationships {
      kind
      person {
        displayName
        ... on Operator {
          relationships {
            kind
            person {
              displayName
            }
          }
        }
      }
    }
  }
}
```

GraphQL selection depth is finite even though the schema permits returning to
`Person` repeatedly. Each selected Object is completed one level at a time.

## 5. Search heterogeneous results with a Union

Interfaces expose fields shared by all implementations. A Union only identifies
which Object types may appear, so every object-specific selection uses a fragment.
Add the search result and Query field:

```graphql ins={1,7}
union SearchResult = Operator | Company | Faction

type Query {
  operator(codename: String!): Operator
  personnel: [Person!]!
  organizations: [Organization!]!
  search(text: String!): [SearchResult!]!
}
```

Run `cargo build`. The generated result contract uses the concrete Union enum:

```rust
type Output = Vec<crate::generated::types::SearchResult>;
```

Implement a small case-insensitive search:

```rust ins={11-34}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::search, C>
    for self::Query
{
    type Output = Vec<crate::generated::types::SearchResult>;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Query::search::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let text = args.text.to_lowercase();
        let mut results = OPERATOR_IDS
            .into_iter()
            .filter(|id| {
                operator_name(id)
                    .is_some_and(|name| name.to_lowercase().contains(text.as_str()))
            })
            .map(|id| {
                crate::generated::types::SearchResult::Operator(operator(id))
            })
            .collect::<Vec<_>>();

        if "rhodes island".contains(text.as_str()) {
            results.push(crate::generated::types::SearchResult::Company(
                rhodes_island(),
            ));
        }
        if "dublinn".contains(text.as_str()) {
            results.push(crate::generated::types::SearchResult::Faction(
                dublinn(),
            ));
        }

        Ok(results)
    }
}
```

Query each possible result using fragments:

```graphql
{
  search(text: "reed") {
    __typename
    ... on Operator {
      codename
    }
    ... on Company {
      name
    }
    ... on Faction {
      name
    }
  }
}
```

Both matching operator records are returned:

```json
{
  "data": {
    "search": [
      { "__typename": "Operator", "codename": "Reed" },
      { "__typename": "Operator", "codename": "Reed the Flame Shadow" }
    ]
  }
}
```

Returning `SearchResult::Operator`, `SearchResult::Company`, or
`SearchResult::Faction` is what establishes `__typename` at runtime. A value
outside those generated variants cannot be returned as this Union.

## 6. Protect nullable files with Context

The application constructs Context for every request. Use it to protect a
nullable personnel field while keeping the public operator data available.

Add the file Object and nullable field:

```graphql ins={1-4}
type PersonnelFile {
  title: String!
  content: String!
}
```

```graphql ins={7}
type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
  files: [PersonnelFile!]
}
```

Run `cargo build`. `PersonnelFile` already has stored `title` and `content`
fields with no leaf resolvers. Define the request Context alongside it:

```rust ins={1-3}
pub struct RequestContext {
    pub can_read_confidential: bool,
}

#[allow(non_camel_case_types, non_snake_case)]
pub struct PersonnelFile {
    pub title: String,
    pub content: String,
}
```

In `src/main.rs`, replace the unit Context in the GraphQL handler:

```rust ins={1-3}
let context = resolvers::RequestContext {
    can_read_confidential: false,
};
```

The other resolvers can remain generic over `C: Sync`. `Operator.files` is the
exception: replace its entire generated impl block, not only the
`unimplemented!()` body. The generated scaffold accepts a generic `C`, but this
resolver must name `RequestContext` before it can access
`can_read_confidential`. The highlighted declaration lines make that change:

```rust ins={1,8,11-22}
impl necrassrs::Resolver<crate::generated::fields::Operator::files, RequestContext>
    for self::Operator
{
    type Output = Option<Vec<self::PersonnelFile>>;

    async fn resolve(
        &self,
        context: &RequestContext,
        _args: crate::generated::types::Operator::files::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        if !context.can_read_confidential {
            return Err(
                necrassrs::ResolverError::new("Personnel files are confidential")
                    .with_extension("code", "FORBIDDEN"),
            );
        }

        Ok(Some(vec![self::PersonnelFile {
            title: "Personnel summary".to_owned(),
            content: operator_name(self.key)
                .map(str::to_owned)
                .ok_or_else(|| necrassrs::ResolverError::new("Unknown operator"))?,
        }]))
    }
}
```

With confidential access disabled, run:

```graphql
{
  operator(codename: "Necrass") {
    codename
    files {
      title
      content
    }
  }
}
```

The `files` field is nullable, so its resolver error does not discard the
successfully completed `codename` field:

```json
{
  "errors": [
    {
      "message": "Personnel files are confidential",
      "locations": [{ "line": 4, "column": 5 }],
      "path": ["operator", "files"],
      "extensions": { "code": "FORBIDDEN" }
    }
  ],
  "data": {
    "operator": {
      "codename": "Necrass",
      "files": null
    }
  }
}
```

Set `can_read_confidential` to `true` and send the same request to receive the
file data instead. Authentication and authorization policy remain application
responsibilities; Context only carries the request-specific decision into the
resolver.

## Final schema

After all sections, `schema/schema.graphql` contains:

```graphql
interface Person {
  id: ID!
  displayName: String!
}

interface Organization {
  id: ID!
  name: String!
}

type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
  files: [PersonnelFile!]
}

type Company implements Organization {
  id: ID!
  name: String!
  personnel: [Person!]!
}

type Faction implements Organization {
  id: ID!
  name: String!
  members: [Person!]!
}

type PersonRelationship {
  kind: RelationshipKind!
  person: Person!
}

type PersonnelFile {
  title: String!
  content: String!
}

enum RelationshipKind {
  SIBLING
  ALTERNATE_FORM
  COOPERATES_WITH
}

union SearchResult = Operator | Company | Faction

type Query {
  operator(codename: String!): Operator
  personnel: [Person!]!
  organizations: [Organization!]!
  search(text: String!): [SearchResult!]!
}
```

Run the final checks from the application directory:

```sh
cargo fmt --check
cargo check --locked
cargo run --locked
```

The completed application demonstrates the distinction between the three
composite result contracts:

| SDL result     | Resolver output                  |
| -------------- | -------------------------------- |
| `Operator`     | `Operator` or `Option<Operator>` |
| `Person`       | `types::Person`                  |
| `Organization` | `types::Organization`            |
| `SearchResult` | `types::SearchResult`            |

An Object value is returned directly. Interface and Union values use generated
enums to state which concrete Object is present. Stored leaf fields complete
directly from the parent struct, while composite and argument-bearing fields
invoke their Object field resolvers.
