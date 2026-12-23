---
title: Personnel Management System
description: Build a GraphQL personnel system with Objects, Interfaces, Unions, recursive relationships, Context, and partial errors.
---

This tutorial builds a personnel management system on top of the server workflow
introduced in the [Tutorial](/docs/tutorial/). Starting from a single
`Query.operator` entry point, you progressively expand the `Operator` Object
with a multi-implementation `Organization` Interface, the `Person` Interface and
recursive relationships, a `SearchResult` Union, and a Context-protected
nullable field.

The example keeps its data deliberately small. It contains four operator records:
Necrass, Reed, Reed the Flame Shadow, and Amiya. Application data and helper
functions live in a dedicated `src/resolvers/data.rs` module so `src/resolvers.rs`
stays focused on SDL-synchronized types and resolver implementations.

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
- Traverse each operator's `Organization` affiliation across `Company` and
  `Faction` implementations.
- Generalize person records through the `Person` Interface and follow recursive
  relationships and organization membership.
- Search across operators and organizations through a Union.
- Return a field-level authorization error without discarding the rest of the
  operator record.

Each section follows the same workflow:

1. Change `schema/schema.graphql`.
2. Run `cargo build` to validate the SDL and synchronize resolver declarations.
3. Keep each generated declaration and normally replace only its `unimplemented!()`
   body (and rename `_args` to `args` when needed). Section 5 also replaces the
   generic Context parameter on one resolver.
4. Restart the server and run the section's query in GraphiQL at
   `http://127.0.0.1:3000/graphiql`.

## Create a fresh application

Install the CLI as described in the [installation guide](/docs/installation/),
then create a new Axum application:

```sh
necrass init personnel-system --framework axum
cd personnel-system
cargo build
```

The initialized application already registers `/graphql` for GraphQL HTTP
requests and `/graphiql` for the bundled GraphiQL playground, along with a
starter `Query.hello` resolver.

## 1. Return a concrete Object

Begin with a direct Object result. Replace `schema/schema.graphql` with:

```graphql title="schema/schema.graphql"
type Operator {
  id: ID!
  codename: String!
}

type Query {
  operator(codename: String!): Operator
}
```

Before running `cargo build`, remove the starter `Query.hello` implementation
from `src/resolvers.rs`. NecrassRs only deletes untouched `::core::unimplemented!()`
stubs automatically; because `necrass init` writes a working `Query.hello` body,
leaving it in place stops synchronization:

```rust title="src/resolvers.rs" del={5-15}
pub struct Query;

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for Query {}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::hello, C> for Query {
    type Output = String;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Query::hello::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(format!("Hello, {}", args.name))
    }
}
```

Now run the build:

```sh
cargo build
```

`src/resolvers.rs` receives a synchronized `Operator` struct with stored `id`
and `codename` fields, plus a single `Query.operator` resolver stub. Because
`Operator.id` and `Operator.codename` take no arguments and return scalars,
NecrassRs resolves them directly from the parent struct without generating
pass-through field resolvers.

Create `src/resolvers/data.rs` to hold the small in-memory dataset and helper
constructors:

```rust title="src/resolvers/data.rs"
const OPERATOR_IDS: [&str; 4] = [
    "necrass",
    "reed",
    "reed-the-flame-shadow",
    "amiya",
];

pub fn operator_name(id: &str) -> Option<&'static str> {
    match id {
        "necrass" => Some("Necrass"),
        "reed" => Some("Reed"),
        "reed-the-flame-shadow" => Some("Reed the Flame Shadow"),
        "amiya" => Some("Amiya"),
        _ => None,
    }
}

pub fn operator(id: &'static str) -> super::Operator {
    let name = operator_name(id).unwrap_or_default().to_owned();
    super::Operator {
        id: necrassrs::Id::from(id),
        codename: name,
    }
}

pub fn operator_by_codename(codename: &str) -> Option<super::Operator> {
    OPERATOR_IDS
        .into_iter()
        .find(|id| operator_name(id) == Some(codename))
        .map(operator)
}
```

Declare `mod data;` at the top of `src/resolvers.rs`, and update the generated
`Query.operator` resolver to delegate to `data::operator_by_codename`:

```rust title="src/resolvers.rs" ins={1}
mod data;

pub struct Query;
```

```rust title="src/resolvers.rs" del={7,10} ins={8,11}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::operator, C> for Query {
    type Output = Option<self::Operator>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::operator::Args,
        args: crate::generated::types::Query::operator::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(data::operator_by_codename(&args.codename))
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

Open GraphiQL at `http://127.0.0.1:3000/graphiql` and run:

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

## 2. Expand `Operator` with an Interface

An operator can belong to different kinds of organizations. Instead of adding a
new root query, expand `Operator` with an `affiliation` field whose type is an
`Organization` Interface implemented by both `Company` and `Faction`.

Update `schema/schema.graphql`:

```graphql title="schema/schema.graphql" ins={1-16,21}
interface Organization {
  id: ID!
  name: String!
}

type Company implements Organization {
  id: ID!
  name: String!
  domain: String!
}

type Faction implements Organization {
  id: ID!
  name: String!
  alignment: String!
}

type Operator {
  id: ID!
  codename: String!
  affiliation: Organization
}

type Query {
  operator(codename: String!): Operator
}
```

Run `cargo build`. NecrassRs creates `Company` and `Faction` structs with stored
fields and appends an `Operator.affiliation` resolver stub whose output type is
a generated enum over all implementing Object types:

```rust
type Output = Option<crate::generated::types::Organization>;
```

Because `Operator.affiliation` needs the operator's internal record key, add an
application-owned `key` field to `Operator` in `src/resolvers.rs`. Keep values
read by child resolvers in application-owned fields rather than stored fields,
since stored fields may hold `Stored::Unselected` or a placeholder when
unselected:

```rust title="src/resolvers.rs" ins={3}
#[allow(non_camel_case_types, non_snake_case)]
pub struct Operator {
    key: &'static str,
    pub id: necrassrs::Id,
    pub codename: String,
}
```

Update `src/resolvers/data.rs` to populate `key` in `operator` and add the
organization constructors and `affiliation_for` lookup:

```rust title="src/resolvers/data.rs" ins={1,8,16-38}
use crate::generated::types::Organization;

// ... OPERATOR_IDS and operator_name unchanged ...

pub fn operator(id: &'static str) -> super::Operator {
    let name = operator_name(id).unwrap_or_default().to_owned();
    super::Operator {
        key: id,
        id: necrassrs::Id::from(id),
        codename: name,
    }
}

// ... operator_by_codename unchanged ...

pub fn rhodes_island() -> super::Company {
    super::Company {
        id: necrassrs::Id::from("rhodes-island"),
        name: "Rhodes Island".to_owned(),
        domain: "Pharmaceuticals".to_owned(),
    }
}

pub fn dublinn() -> super::Faction {
    super::Faction {
        id: necrassrs::Id::from("dublinn"),
        name: "Dublinn".to_owned(),
        alignment: "Independent".to_owned(),
    }
}

pub fn affiliation_for(key: &str) -> Result<Organization, necrassrs::ResolverError> {
    match key {
        "necrass" => Ok(Organization::Faction(dublinn())),
        "reed" | "reed-the-flame-shadow" | "amiya" => Ok(Organization::Company(rhodes_island())),
        _ => Err(necrassrs::ResolverError::new("Unknown operator")),
    }
}
```

Replace the generated `Operator.affiliation` stub body in `src/resolvers.rs`:

```rust title="src/resolvers.rs" del={11} ins={12}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Operator::affiliation, C>
    for self::Operator
{
    type Output = Option<crate::generated::types::Organization>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Operator::affiliation::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(Some(data::affiliation_for(self.key)?))
    }
}
```

Stop the previous server if it is still running, then format and restart it:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphiql`. Query two operators with
aliases to observe both concrete `Organization` variants side by side:

```graphql
{
  necrass: operator(codename: "Necrass") {
    codename
    affiliation {
      __typename
      id
      name
      ... on Company {
        domain
      }
      ... on Faction {
        alignment
      }
    }
  }
  reed: operator(codename: "Reed") {
    codename
    affiliation {
      __typename
      id
      name
      ... on Company {
        domain
      }
      ... on Faction {
        alignment
      }
    }
  }
}
```

The `__typename` field reflects which generated enum variant `Operator.affiliation`
returned, and each inline fragment resolves only for its matching concrete type:

```json
{
  "data": {
    "necrass": {
      "codename": "Necrass",
      "affiliation": {
        "__typename": "Faction",
        "id": "dublinn",
        "name": "Dublinn",
        "alignment": "Independent"
      }
    },
    "reed": {
      "codename": "Reed",
      "affiliation": {
        "__typename": "Company",
        "id": "rhodes-island",
        "name": "Rhodes Island",
        "domain": "Pharmaceuticals"
      }
    }
  }
}
```

## 3. Add `Person` membership and recursive relationships

Next, generalize `Operator` with a `Person` Interface so both organization
membership (`Company.personnel`, `Faction.members`) and person-to-person
relationships (`Operator.relationships`) share a common contract.

Update `schema/schema.graphql`:

```graphql title="schema/schema.graphql" del={36} ins={1-4,11-20,26,33,37,39,42}
interface Person {
  id: ID!
  displayName: String!
}

interface Organization {
  id: ID!
  name: String!
}

enum RelationshipKind {
  SIBLING
  ALTERNATE_FORM
  COOPERATES_WITH
}

type PersonRelationship {
  kind: RelationshipKind!
  person: Person!
}

type Company implements Organization {
  id: ID!
  name: String!
  domain: String!
  personnel: [Person!]!
}

type Faction implements Organization {
  id: ID!
  name: String!
  alignment: String!
  members: [Person!]!
}

type Operator {
type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
}

type Query {
  operator(codename: String!): Operator
}
```

Run `cargo build`. Synchronization adds `pub displayName: String` to `Operator`,
creates `pub struct PersonRelationship`, and appends stubs for `Company.personnel`,
`Faction.members`, `Operator.relationships`, and `PersonRelationship.person`.
This build then reports a Rust compile error in `src/resolvers/data.rs`
(`missing field displayName in initializer of resolvers::Operator`) until you
update `data::operator` below.

Add an application-owned `person_id` field to `PersonRelationship` in
`src/resolvers.rs` so each edge stores only the related person's identifier
(avoiding recursively sized Rust values):

```rust title="src/resolvers.rs" ins={4}
#[allow(non_camel_case_types, non_snake_case)]
pub struct PersonRelationship {
    pub kind: crate::generated::types::RelationshipKind,
    person_id: &'static str,
}
```

Update `src/resolvers/data.rs` to populate `displayName` and add the `Person`,
membership, and relationship helpers:

```rust title="src/resolvers/data.rs" del={1} ins={2,11,18-20,24-69}
use crate::generated::types::Organization;
use crate::generated::types::{Organization, Person, RelationshipKind};

// ... OPERATOR_IDS and operator_name unchanged ...

pub fn operator(id: &'static str) -> super::Operator {
    let name = operator_name(id).unwrap_or_default().to_owned();
    super::Operator {
        key: id,
        id: necrassrs::Id::from(id),
        displayName: name.clone(),
        codename: name,
    }
}

// ... operator_by_codename unchanged ...

pub fn person(id: &'static str) -> Person {
    Person::Operator(operator(id))
}

// ... rhodes_island, dublinn, and affiliation_for unchanged ...

pub fn company_personnel() -> Vec<Person> {
    ["reed", "reed-the-flame-shadow", "amiya"]
        .into_iter()
        .map(person)
        .collect()
}

pub fn faction_members() -> Vec<Person> {
    vec![person("necrass")]
}

pub fn relationships_for(
    key: &str,
) -> Result<Vec<super::PersonRelationship>, necrassrs::ResolverError> {
    match key {
        "necrass" => Ok(vec![super::PersonRelationship {
            kind: RelationshipKind::SIBLING,
            person_id: "reed",
        }]),
        "reed" => Ok(vec![
            super::PersonRelationship {
                kind: RelationshipKind::SIBLING,
                person_id: "necrass",
            },
            super::PersonRelationship {
                kind: RelationshipKind::ALTERNATE_FORM,
                person_id: "reed-the-flame-shadow",
            },
        ]),
        "reed-the-flame-shadow" => Ok(vec![
            super::PersonRelationship {
                kind: RelationshipKind::ALTERNATE_FORM,
                person_id: "reed",
            },
            super::PersonRelationship {
                kind: RelationshipKind::COOPERATES_WITH,
                person_id: "amiya",
            },
        ]),
        "amiya" => Ok(vec![super::PersonRelationship {
            kind: RelationshipKind::COOPERATES_WITH,
            person_id: "reed-the-flame-shadow",
        }]),
        _ => Err(necrassrs::ResolverError::new("Unknown operator")),
    }
}
```

Replace the four new `::core::unimplemented!()` stub bodies in
`src/resolvers.rs`:

```rust title="src/resolvers.rs" del={11,24,39,54} ins={12,25,40,55}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Company::personnel, C>
    for self::Company
{
    type Output = Vec<crate::generated::types::Person>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Company::personnel::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(data::company_personnel())
    }
}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Faction::members, C> for self::Faction {
    type Output = Vec<crate::generated::types::Person>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Faction::members::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(data::faction_members())
    }
}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Operator::relationships, C>
    for self::Operator
{
    type Output = Vec<self::PersonRelationship>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Operator::relationships::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        data::relationships_for(self.key)
    }
}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::PersonRelationship::person, C>
    for self::PersonRelationship
{
    type Output = crate::generated::types::Person;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::PersonRelationship::person::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(data::person(self.person_id))
    }
}
```

Restart the server:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphiql` and traverse organization
membership and recursive relationships from the same `Query.operator` entry
point:

```graphql
{
  operator(codename: "Necrass") {
    codename
    affiliation {
      __typename
      name
      ... on Faction {
        members {
          displayName
        }
      }
    }
    relationships {
      kind
      person {
        displayName
        ... on Operator {
          affiliation {
            __typename
            name
            ... on Company {
              personnel {
                displayName
              }
            }
          }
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
`Person` repeatedly. Each selected Object completes one level at a time:

```json
{
  "data": {
    "operator": {
      "codename": "Necrass",
      "affiliation": {
        "__typename": "Faction",
        "name": "Dublinn",
        "members": [{ "displayName": "Necrass" }]
      },
      "relationships": [
        {
          "kind": "SIBLING",
          "person": {
            "displayName": "Reed",
            "affiliation": {
              "__typename": "Company",
              "name": "Rhodes Island",
              "personnel": [
                { "displayName": "Reed" },
                { "displayName": "Reed the Flame Shadow" },
                { "displayName": "Amiya" }
              ]
            },
            "relationships": [
              { "kind": "SIBLING", "person": { "displayName": "Necrass" } },
              { "kind": "ALTERNATE_FORM", "person": { "displayName": "Reed the Flame Shadow" } }
            ]
          }
        }
      ]
    }
  }
}
```

## 4. Search heterogeneous results with a Union

Interfaces expose fields shared by all implementations. A Union only identifies
which Object types may appear, so every object-specific selection uses a
fragment. Add a `SearchResult` Union and a `Query.search` field to
`schema/schema.graphql`:

```graphql title="schema/schema.graphql" ins={1,5}
union SearchResult = Operator | Company | Faction

type Query {
  operator(codename: String!): Operator
  search(text: String!): [SearchResult!]!
}
```

Run `cargo build`. The generated `Query.search` contract uses the concrete Union
enum:

```rust
type Output = Vec<crate::generated::types::SearchResult>;
```

Append a small case-insensitive search helper to `src/resolvers/data.rs`:

```rust title="src/resolvers/data.rs" ins={1-21}
pub fn search(text: &str) -> Vec<crate::generated::types::SearchResult> {
    use crate::generated::types::SearchResult;

    let text = text.to_lowercase();
    let mut results = OPERATOR_IDS
        .into_iter()
        .filter(|id| {
            operator_name(id).is_some_and(|name| name.to_lowercase().contains(text.as_str()))
        })
        .map(|id| SearchResult::Operator(operator(id)))
        .collect::<Vec<_>>();

    if "rhodes island".contains(text.as_str()) {
        results.push(SearchResult::Company(rhodes_island()));
    }
    if "dublinn".contains(text.as_str()) {
        results.push(SearchResult::Faction(dublinn()));
    }

    results
}
```

Update the generated `Query.search` resolver in `src/resolvers.rs`:

```rust title="src/resolvers.rs" del={7,10} ins={8,11}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::search, C> for Query {
    type Output = Vec<crate::generated::types::SearchResult>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::search::Args,
        args: crate::generated::types::Query::search::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        Ok(data::search(&args.text))
    }
}
```

Restart the server:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphiql` and query each possible
result type with inline fragments:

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
`SearchResult::Faction` establishes `__typename` at runtime. A value outside
those generated variants cannot be returned for this Union.

## 5. Protect nullable files with Context

The application constructs Context for every request. Expand `Operator` one more
time with a nullable `files` field protected by Context so confidential errors
do not discard the public operator fields.

Add `PersonnelFile` and `Operator.files` to `schema/schema.graphql`:

```graphql title="schema/schema.graphql" ins={1-4,12}
type PersonnelFile {
  title: String!
  content: String!
}

type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
  files: [PersonnelFile!]
}
```

Run `cargo build`. `PersonnelFile` is generated with stored `title` and
`content` fields, and `Operator.files` receives a new resolver stub.

Append the file lookup helper to `src/resolvers/data.rs`:

```rust title="src/resolvers/data.rs" ins={1-12}
pub fn personnel_files(
    key: &str,
) -> Result<Vec<super::PersonnelFile>, necrassrs::ResolverError> {
    let content = operator_name(key)
        .map(str::to_owned)
        .ok_or_else(|| necrassrs::ResolverError::new("Unknown operator"))?;

    Ok(vec![super::PersonnelFile {
        title: "Personnel summary".to_owned(),
        content,
    }])
}
```

Define `RequestContext` alongside `PersonnelFile` in `src/resolvers.rs`:

```rust title="src/resolvers.rs" ins={1-3}
pub struct RequestContext {
    pub can_read_confidential: bool,
}

#[allow(non_camel_case_types, non_snake_case)]
pub struct PersonnelFile {
    pub title: String,
    pub content: String,
}
```

In `src/main.rs`, replace the unit Context inside `graphql` with
`resolvers::RequestContext`:

```rust title="src/main.rs" del={5} ins={6-8}
async fn graphql(
    State(state): State<Arc<AppState>>,
    GraphQLRequest(request): GraphQLRequest,
) -> GraphQLResponse {
    let context = ();
    let context = resolvers::RequestContext {
        can_read_confidential: false,
    };
    GraphQLResponse(
        necrassrs::execute_with_options(
            &state.schema,
            &request,
            &state.dispatcher,
            &context,
            state.execution_options,
        )
        .await,
    )
}
```

The other resolvers can remain generic over `C: Sync`. `Operator.files` is the
exception: replace its generic Context parameter with `RequestContext` so it can
read `context.can_read_confidential`:

```rust title="src/resolvers.rs" del={1,9,13} ins={2-4,10,14-21}
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Operator::files, C> for self::Operator {
impl necrassrs::Resolver<crate::generated::fields::Operator::files, RequestContext>
    for self::Operator
{
    type Output = Option<Vec<self::PersonnelFile>>;

    async fn resolve(
        &self,
        _context: &C,
        context: &RequestContext,
        _args: crate::generated::types::Operator::files::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        ::core::unimplemented!()
        if !context.can_read_confidential {
            return Err(
                necrassrs::ResolverError::new("Personnel files are confidential")
                    .with_extension("code", "FORBIDDEN"),
            );
        }

        Ok(Some(data::personnel_files(self.key)?))
    }
}
```

Restart the server:

```sh
cargo fmt
cargo run
```

Open GraphiQL at `http://127.0.0.1:3000/graphiql` and run:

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

Because `files` is nullable, its resolver error does not discard the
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

Set `can_read_confidential` to `true`, restart the server, and run the same
query to receive the file data instead. Authentication and authorization policy
remain application responsibilities; Context only carries the request-specific
decision into the resolver.

## Final schema

After all sections, `schema/schema.graphql` contains:

```graphql title="schema/schema.graphql"
interface Person {
  id: ID!
  displayName: String!
}

interface Organization {
  id: ID!
  name: String!
}

enum RelationshipKind {
  SIBLING
  ALTERNATE_FORM
  COOPERATES_WITH
}

type PersonRelationship {
  kind: RelationshipKind!
  person: Person!
}

type PersonnelFile {
  title: String!
  content: String!
}

type Company implements Organization {
  id: ID!
  name: String!
  domain: String!
  personnel: [Person!]!
}

type Faction implements Organization {
  id: ID!
  name: String!
  alignment: String!
  members: [Person!]!
}

type Operator implements Person {
  id: ID!
  displayName: String!
  codename: String!
  affiliation: Organization
  relationships: [PersonRelationship!]!
  files: [PersonnelFile!]
}

union SearchResult = Operator | Company | Faction

type Query {
  operator(codename: String!): Operator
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
