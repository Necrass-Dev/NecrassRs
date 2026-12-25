use necrassrs::GraphQLInput;

pub struct Query;

impl crate::generated::resolvers::QueryResolver<crate::Context> for Query {}

#[allow(non_camel_case_types, non_snake_case)]
#[derive(Clone)]
pub struct Task {
    pub id: necrassrs::Id,
    pub title: String,
    pub status: crate::generated::types::TaskStatus,
    assignee_id: Option<String>,
}

pub struct Board {
    tasks: Vec<Task>,
}

impl Board {
    pub fn seeded() -> Self {
        Self {
            tasks: seed_tasks(),
        }
    }
}
impl necrassrs::Resolver<crate::generated::fields::Query::task, crate::Context> for Query {
    type Output = Option<self::Task>;

    async fn resolve(
        &self,
        context: &crate::Context,
        args: crate::generated::types::Query::task::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(context
            .lock_board()?
            .tasks
            .iter()
            .find(|task| task.id == args.id)
            .cloned())
    }
}

impl necrassrs::Resolver<crate::generated::fields::Query::tasks, crate::Context> for Query {
    type Output = Vec<self::Task>;

    async fn resolve(
        &self,
        context: &crate::Context,
        _args: crate::generated::types::Query::tasks::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(context.lock_board()?.tasks.clone())
    }
}

fn seed_tasks() -> Vec<Task> {
    vec![
        Task {
            id: necrassrs::Id::from("1"),
            title: "Write the schema".to_owned(),
            status: crate::generated::types::TaskStatus::DONE,
            assignee_id: Some("alice".to_owned()),
        },
        Task {
            id: necrassrs::Id::from("2"),
            title: "Implement the resolvers".to_owned(),
            status: crate::generated::types::TaskStatus::OPEN,
            assignee_id: None,
        },
    ]
}

#[allow(non_camel_case_types, non_snake_case)]
pub struct Member {
    pub id: necrassrs::Id,
    pub name: String,
}

impl<C: Sync> necrassrs::Resolver<crate::generated::fields::Task::assignee, C> for self::Task {
    type Output = Option<self::Member>;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Task::assignee::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        Ok(self.assignee_id.as_deref().and_then(member))
    }
}

fn member(id: &str) -> Option<Member> {
    let name = match id {
        "alice" => "Alice",
        "bob" => "Bob",
        _ => return None,
    };
    Some(Member {
        id: necrassrs::Id::from(id),
        name: name.to_owned(),
    })
}

#[allow(non_camel_case_types)]
pub struct Mutation;

#[allow(non_snake_case)]
impl crate::generated::resolvers::MutationResolver<crate::Context> for self::Mutation {}

impl necrassrs::Resolver<crate::generated::fields::Mutation::completeTask, crate::Context>
    for self::Mutation
{
    type Output = self::Task;

    async fn resolve(
        &self,
        context: &crate::Context,
        args: crate::generated::types::Mutation::completeTask::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        let mut board = context.lock_board()?;
        let task = board
            .tasks
            .iter_mut()
            .find(|task| task.id == args.id)
            .ok_or_else(|| necrassrs::ResolverError::new("Task not found"))?;
        task.status = crate::generated::types::TaskStatus::DONE;
        Ok(task.clone())
    }
}

impl necrassrs::Resolver<crate::generated::fields::Mutation::createTask, crate::Context>
    for self::Mutation
{
    type Output = self::Task;

    async fn resolve(
        &self,
        context: &crate::Context,
        args: crate::generated::types::Mutation::createTask::Args,
    ) -> Result<Self::Output, necrassrs::ResolverError> {
        if args.title.trim().is_empty() {
            return Err(necrassrs::ResolverError::new("Task title cannot be empty"));
        }
        let assignee_id = match args.assigneeId {
            GraphQLInput::Value(id) if member(id.as_str()).is_none() => {
                return Err(necrassrs::ResolverError::new("Unknown member"));
            }
            GraphQLInput::Value(id) => Some(id.as_str().to_owned()),
            GraphQLInput::Undefined | GraphQLInput::Null => None,
        };

        let mut board = context.lock_board()?;
        let task = Task {
            id: necrassrs::Id::from((board.tasks.len() + 1).to_string()),
            title: args.title,
            status: crate::generated::types::TaskStatus::OPEN,
            assignee_id,
        };
        board.tasks.push(task.clone());
        Ok(task)
    }
}
