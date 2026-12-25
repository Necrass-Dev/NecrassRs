---
title: Objects & Resolvers
description: Implement root and child field resolvers, populate stored Object fields, carry private parent data, return Interfaces and Unions, and gate expensive fields on child selection.
---

Your SDL decides which Rust structs and resolver implementations exist. `cargo
build` writes the declarations to `src/resolvers.rs`, and you fill in the bodies.
This guide covers the shapes you meet in everyday resolvers. The examples return
literal values; [Context & Errors](/docs/context-and-errors/) shows how to reach
a database instead.

## Root types and field resolvers

Start with a query and a mutation root:

```graphql title="schema/schema.graphql"
type Query {
  serverVersion: String!
  task(id: ID!): Task
}

type Mutation {
  createTask(title: String!): Task!
}
```

After a build, `src/resolvers.rs` contains one empty struct and one marker
implementation per root type:

```rust title="src/resolvers.rs"
#[allow(non_camel_case_types)]
pub struct Query;

#[allow(non_camel_case_types)]
pub struct Mutation;

#[allow(non_snake_case)]
impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}

#[allow(non_snake_case)]
impl<C: Sync> crate::generated::resolvers::MutationResolver<C> for self::Mutation {}
```

The structs are empty because a root has no parent value. Each root field also
gets its own `necrassrs::Resolver` implementation. The
first type parameter names the field, `Output` follows the SDL result type, and
the generated body is `::core::unimplemented!()`. Replace that body:

```rust title="src/resolvers.rs"
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::serverVersion, C>
    for self::Query
{
    type Output = String;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::serverVersion::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(env!("CARGO_PKG_VERSION").to_owned())
    }
}
```

Generated stubs name unused parameters `_context` and `_args`. Rename them when
you start using them; later builds keep your names and your body.

Query root fields run concurrently, as do sibling fields in nested selections.
Top-level mutation fields run one at a time in document order. Do not rely on
one query field finishing before another; see
[Scheduling and ordering](/docs/execution-model/#scheduling-and-ordering).

## Objects and stored fields

Every non-root Object type becomes a struct in `crate::resolvers`:

```graphql title="schema/schema.graphql"
enum Status {
  OPEN
  CLOSED
}

type Task {
  id: ID!
  title: String!
  status: Status!
  dueDate: String
  tags: [String!]!
  titleExcerpt(length: Int!): String!
  author: Member!
}

type Member {
  id: ID!
  name: String!
}
```

```rust title="src/resolvers.rs (generated)"
#[allow(non_camel_case_types, non_snake_case)]
pub struct Task {
    pub id: necrassrs::Id,
    pub title: String,
    pub status: crate::generated::types::Status,
    pub dueDate: Option<String>,
    pub tags: Vec<String>,
}
```

The build sorts the fields of a non-root Object into two groups:

- **Stored fields** take no arguments and return a scalar or enum, including
  nullable and list forms. They become `pub` struct fields. The resolver that
  returns the struct supplies their values, and the generated dispatcher reads
  them without another resolver call.
- **Resolver fields** take arguments or return an Object, Interface, or Union.
  They get a `Resolver` implementation on the struct. Here those are
  `Task.titleExcerpt` and `Task.author`.

A resolver field runs only when the query selects it. A stored field is computed
whenever its parent is built, unless you
[gate it on the selection](#fallible-or-selection-gated-stored-fields).

## Passing internal data through the parent

`Task.author` needs a key that clients should not see. Add a private field for it
to the generated struct:

```rust title="src/resolvers.rs" ins={4}
#[allow(non_camel_case_types, non_snake_case)]
pub struct Task {
    // Generated stored fields stay here.
    author_id: i64,
}
```

Builds preserve struct fields whose names match no SDL field on that type. The
parent resolver sets them together with the stored fields:

```rust title="src/resolvers.rs (Query.task body)"
if args.id.as_str() != "1" {
    return Ok(None);
}

Ok(Some(self::Task {
    id: args.id,
    title: "Write the guide".to_owned(),
    status: crate::generated::types::Status::OPEN,
    dueDate: None,
    tags: vec!["docs".to_owned()],
    author_id: 7,
}))
```

Child resolvers receive that struct as `&self`:

```rust title="src/resolvers.rs"
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Task::author, C> for self::Task {
    type Output = self::Member;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Task::author::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(self::Member {
            id: necrassrs::Id::from(self.author_id.to_string()),
            name: "Sheri".to_owned(),
        })
    }
}
```

Read lookup keys from application-owned fields such as `author_id`, not from
stored fields such as `id`. A stored field can later be wrapped in
`necrassrs::Stored<T>` and hold `Stored::Unselected` when the client did not ask
for it. A private key is present whatever the client selected.

If each task loads its author separately, a list of tasks causes one lookup per
item. [Batch Loading](/docs/batch-loading/) combines those lookups.

## Returning Interfaces and Unions

An Interface or Union result needs a Rust value that says which concrete Object
it holds:

```graphql title="schema/schema.graphql"
interface Named {
  name: String!
}

type Member implements Named {
  id: ID!
  name: String!
}

type Team implements Named {
  name: String!
  size: Int!
}

union SearchResult = Task | Team

extend type Query {
  owner(taskId: ID!): Named
  search(term: String!): [SearchResult!]!
}
```

NecrassRs generates an enum for each abstract type. Its variants wrap your
Object structs:

```rust title="generated::types (excerpt)"
pub enum Named {
    Member(crate::resolvers::Member),
    Team(crate::resolvers::Team),
}

pub enum SearchResult {
    Task(crate::resolvers::Task),
    Team(crate::resolvers::Team),
}
```

Return the variant that matches the value:

```rust title="src/resolvers.rs (Query.owner body)"
use crate::generated::types::Named;

Ok(match args.taskId.as_str() {
    "1" => Some(Named::Member(self::Member {
        id: necrassrs::Id::from("7"),
        name: "Sheri".to_owned(),
    })),
    "2" => Some(Named::Team(self::Team {
        name: "Documentation".to_owned(),
        size: 4,
    })),
    _ => None,
})
```

The variant sets `__typename` and selects which struct handles the child fields.
Unions work the same way: `Query.search` returns `Vec<SearchResult>`.

## Fallible or selection-gated stored fields

Leave stored fields as plain values until one is expensive or can fail on its
own. Then wrap its type in `necrassrs::Stored<T>`. For this schema:

```graphql title="schema/schema.graphql"
type Project {
  name: String!
  openTaskCount: Int
}

extend type Query {
  project(id: ID!): Project
}
```

Edit the generated struct. Builds keep the wrapper and update only the type
inside it:

```rust title="src/resolvers.rs" ins={4}
#[allow(non_camel_case_types, non_snake_case)]
pub struct Project {
    pub name: String,
    pub openTaskCount: necrassrs::Stored<Option<i32>>,
}
```

`Stored` has three variants: `Value(T)`, `Error(ResolverError)`, and
`Unselected`. The `Args` of any field that returns an Object, Interface, or Union
has a `selection()` method, so the parent can skip work the client did not
request. In this example, `count_open_tasks` is your own async function returning
`Result<i32, necrassrs::ResolverError>`:

```rust title="src/resolvers.rs"
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Query::project, C> for self::Query {
    type Output = Option<self::Project>;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Query::project::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let open_task_count = if args
            .selection()
            .contains::<crate::generated::fields::Project::openTaskCount>()
        {
            match count_open_tasks(args.id.as_str()).await {
                Ok(count) => necrassrs::Stored::Value(Some(count)),
                Err(error) => necrassrs::Stored::Error(error),
            }
        } else {
            necrassrs::Stored::Unselected
        };

        Ok(Some(self::Project {
            name: "Documentation".to_owned(),
            openTaskCount: open_task_count,
        }))
    }
}
```

`Stored::Error` reports the failure at `project.openTaskCount`, so `name` still
reaches the client. Returning `Err` from the resolver would fail the whole
`project` field.

`selection()` covers immediate children only. When the parent field returns an
Interface or Union, pass the marker of a concrete Object field, such as
`fields::Team::size`; the answer applies to values of that Object type. See
[Stored fields and child selection](/docs/type-mappings/#stored-fields-and-child-selection)
for the exact rules.
