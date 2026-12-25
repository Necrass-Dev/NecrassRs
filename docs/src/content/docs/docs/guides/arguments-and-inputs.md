---
title: Arguments & Inputs
description: Read generated field arguments, distinguish omitted and null inputs with GraphQLInput, apply defaults, and match OneOf and recursive input objects.
---

NecrassRs validates and converts request inputs before it calls your resolver.
The resolver receives typed Rust values, never raw JSON. This guide shows how to
read them and how to handle inputs that may be missing or null.

## Generated Args structs

Each resolver field has an `Args` struct at
`crate::generated::types::<Object>::<field>::Args`. Input objects and enums live
directly under `crate::generated::types`:

```graphql title="schema/schema.graphql"
type Mutation {
  createTask(projectId: ID!, input: CreateTaskInput!): Task!
}

input CreateTaskInput {
  title: String!
  priority: Int!
}

type Task {
  id: ID!
  title: String!
  dueDate: String
}
```

```rust title="generated::types (excerpt)"
pub struct CreateTaskInput {
    pub title: String,
    pub priority: i32,
}

pub mod Mutation {
    pub mod createTask {
        pub struct Args {
            pub projectId: necrassrs::Id,
            pub input: super::super::CreateTaskInput,
        }
    }
}
```

Rust field names keep the SDL spelling. Non-null inputs map to plain types:
`String!` to `String`, `Int!` to `i32`, and `ID!` to `necrassrs::Id`. Read an
`Id` with `.as_str()`. The resolver owns `args`, so it can move values out
without cloning. Replace the generated `::core::unimplemented!()` body:

```rust title="src/resolvers.rs (Mutation.createTask body)"
if !(1..=5).contains(&args.input.priority) {
    return Err(necrassrs::ResolverError::new(
        "priority must be between 1 and 5",
    ));
}

insert_task(args.projectId.as_str(), args.input.title, args.input.priority).await
```

Functions such as `insert_task` on this page stand for your own data access.
GraphQL checks types, not business rules, so the priority range is the
resolver's job. [Rust mappings](/docs/type-mappings/#rust-mappings) lists every
scalar and list form.

## Three-state nullable inputs

A nullable input can be omitted, set to `null`, or given a value. An update
mutation usually needs all three: leave the field alone, clear it, or replace it.
`Option<T>` has only two states, so nullable inputs use
`necrassrs::GraphQLInput<T>`:

```graphql title="schema/schema.graphql"
input UpdateTaskInput {
  title: String
  dueDate: String
}

extend type Mutation {
  updateTask(id: ID!, input: UpdateTaskInput!): Task
}
```

```rust title="generated::types (excerpt)"
pub struct UpdateTaskInput {
    pub title: necrassrs::GraphQLInput<String>,
    pub dueDate: necrassrs::GraphQLInput<String>,
}
```

Match every state in the resolver:

```rust title="src/resolvers.rs"
impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Mutation::updateTask, C>
    for self::Mutation
{
    type Output = Option<self::Task>;

    async fn resolve(
        &self,
        _context: &C,
        args: crate::generated::types::Mutation::updateTask::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        use necrassrs::GraphQLInput;

        let Some(mut task) = load_task(args.id.as_str()).await? else {
            return Ok(None);
        };

        match args.input.title {
            GraphQLInput::Undefined => {}
            GraphQLInput::Null => {
                return Err(necrassrs::ResolverError::new("title cannot be cleared"));
            }
            GraphQLInput::Value(title) => task.title = title,
        }

        match args.input.dueDate {
            GraphQLInput::Undefined => {}
            GraphQLInput::Null => task.dueDate = None,
            GraphQLInput::Value(due_date) => task.dueDate = Some(due_date),
        }

        save_task(&task).await?;
        Ok(Some(task))
    }
}
```

| Request input               | `args.input.dueDate`          | Effect                    |
| --------------------------- | ----------------------------- | ------------------------- |
| `{}`                        | `GraphQLInput::Undefined`     | Keeps the current date    |
| `{ dueDate: null }`         | `GraphQLInput::Null`          | Clears the date to `None` |
| `{ dueDate: "2030-01-15" }` | `GraphQLInput::Value(String)` | Sets the new date         |

`title` is nullable in the input so that clients can omit it, but `Task.title` is
`String!`. The resolver therefore rejects an explicit `null`.

## Defaults and null

An SDL default replaces an omitted input. It does not replace an explicit
`null`:

```graphql title="schema/schema.graphql"
enum Status {
  OPEN
  CLOSED
}

type Query {
  tasks(status: Status = OPEN, filter: TaskFilter = {}): [Task!]!
}
```

| Request                 | `args.status`                         |
| ----------------------- | ------------------------------------- |
| `{ tasks { id } }`      | `GraphQLInput::Value(Status::OPEN)`   |
| `tasks(status: CLOSED)` | `GraphQLInput::Value(Status::CLOSED)` |
| `tasks(status: null)`   | `GraphQLInput::Null`                  |

The argument type is still nullable, so the Rust type is
`GraphQLInput<Status>` even though `Undefined` cannot occur here. You can give
`null` its own meaning, such as "any status":

```rust title="src/resolvers.rs (Query.tasks body)"
use necrassrs::GraphQLInput;

let status = match args.status {
    GraphQLInput::Value(status) => Some(status),
    GraphQLInput::Null | GraphQLInput::Undefined => None,
};
let mut tasks = list_tasks(status).await?;

if let GraphQLInput::Value(filter) = &args.filter {
    tasks.retain(|task| matches_filter(task, filter));
}
Ok(tasks)
```

[Recursive input objects](#recursive-input-objects) defines `TaskFilter` and
`matches_filter`.

If `null` should not be accepted, declare the argument as
`status: Status! = OPEN`. Clients can still omit it, and the Rust type becomes
plain `Status`. See
[Input presence and defaults](/docs/type-mappings/#input-presence-and-defaults)
for how variables and nested defaults combine.

## Mutually exclusive inputs

Use `@oneOf` when a client must choose exactly one way to identify something:

```graphql title="schema/schema.graphql"
input UserBy @oneOf {
  id: ID
  email: String
}

type User {
  id: ID!
  email: String!
}

extend type Query {
  user(by: UserBy!): User
}
```

The input becomes an enum with one variant per field. Variant names keep the SDL
spelling, and the payload has no `GraphQLInput` wrapper:

```rust title="generated::types (excerpt)"
pub enum UserBy {
    id(necrassrs::Id),
    email(String),
}
```

```rust title="src/resolvers.rs (Query.user body)"
use crate::generated::types::UserBy;

match args.by {
    UserBy::id(id) => find_user_by_id(id.as_str()).await,
    UserBy::email(email) => find_user_by_email(&email).await,
}
```

Inputs such as `{}`, `{ id: null }`, and `{ id: "1", email: "a@example.com" }`
are rejected before the resolver runs, so it needs no check for them.

## Recursive input objects

An input object can refer to itself, which suits nested filters:

```graphql title="schema/schema.graphql"
input TaskFilter {
  titleContains: String
  not: TaskFilter
  anyOf: [TaskFilter!]
}
```

```rust title="generated::types (excerpt)"
pub struct TaskFilter {
    pub titleContains: necrassrs::GraphQLInput<String>,
    pub not: necrassrs::GraphQLInput<Box<TaskFilter>>,
    pub anyOf: necrassrs::GraphQLInput<Vec<TaskFilter>>,
}
```

The single edge `not` is boxed because a Rust struct cannot contain itself
directly. The list edge needs no box. Both work with an ordinary recursive
function:

```rust title="src/resolvers.rs"
fn matches_filter(task: &Task, filter: &crate::generated::types::TaskFilter) -> bool {
    use necrassrs::GraphQLInput;

    let title = match &filter.titleContains {
        GraphQLInput::Value(text) => task.title.contains(text.as_str()),
        GraphQLInput::Null | GraphQLInput::Undefined => true,
    };
    let not = match &filter.not {
        GraphQLInput::Value(inner) => !matches_filter(task, inner),
        GraphQLInput::Null | GraphQLInput::Undefined => true,
    };
    let any_of = match &filter.anyOf {
        GraphQLInput::Value(filters) => filters.iter().any(|inner| matches_filter(task, inner)),
        GraphQLInput::Null | GraphQLInput::Undefined => true,
    };

    title && not && any_of
}
```

[Recursive inputs](/docs/type-mappings/#recursive-inputs) describes boxing for
mutual recursion and OneOf payloads. To apply the same validation rule to many
arguments or input fields, declare it in SDL and implement `InputDirective`; see
[Schema Directives](/docs/directives/).
