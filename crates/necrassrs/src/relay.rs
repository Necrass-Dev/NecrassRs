//! Runtime helpers for Relay Cursor Connections and Global Object Identification.
//!
//! Applications keep writing `PageInfo`, `*Connection`, `*Edge`, and `Node` in SDL.
//! This module supplies specification-aligned pagination argument validation,
//! `PageInfo` and `Connection` builders, a `Cursor` encoding trait, and `GlobalId`
//! helpers without adding external encoding dependencies.

use crate::{GraphQLInput, Id, ResolverError};
use std::fmt;

/// Errors returned by Relay pagination, cursor, and global ID helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    /// A pagination limit argument (`first` or `last`) was negative.
    NegativeLimit {
        /// Name of the offending GraphQL argument (`"first"` or `"last"`).
        argument: &'static str,
        /// The negative integer supplied by the caller.
        value: i32,
    },
    /// Conflicting pagination arguments were supplied to a single-direction helper.
    ConflictingArguments {
        /// Human-readable description of the conflicting argument combination.
        message: &'static str,
    },
    /// A cursor string could not be decoded.
    InvalidCursor(String),
    /// A global ID could not be constructed or decoded.
    InvalidGlobalId(String),
}

impl fmt::Display for RelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NegativeLimit { argument, value } => {
                write!(
                    f,
                    "argument `{argument}` must not be negative (got {value})"
                )
            }
            Self::ConflictingArguments { message } => f.write_str(message),
            Self::InvalidCursor(message) => write!(f, "invalid cursor: {message}"),
            Self::InvalidGlobalId(message) => write!(f, "invalid global ID: {message}"),
        }
    }
}

impl std::error::Error for RelayError {}

impl From<RelayError> for ResolverError {
    fn from(error: RelayError) -> Self {
        ResolverError::new(error.to_string())
    }
}

/// Converts a generated `first` or `last` argument into an optional signed limit.
pub trait IntoPaginationLimit {
    /// Extracts the supplied integer limit, treating omitted and explicit `null` as `None`.
    fn into_pagination_limit(self) -> Option<i32>;
}

impl IntoPaginationLimit for i32 {
    fn into_pagination_limit(self) -> Option<i32> {
        Some(self)
    }
}

impl IntoPaginationLimit for Option<i32> {
    fn into_pagination_limit(self) -> Option<i32> {
        self
    }
}

impl IntoPaginationLimit for GraphQLInput<i32> {
    fn into_pagination_limit(self) -> Option<i32> {
        match self {
            GraphQLInput::Undefined | GraphQLInput::Null => None,
            GraphQLInput::Value(value) => Some(value),
        }
    }
}

/// Converts a generated `after` or `before` argument into an optional cursor string.
pub trait IntoPaginationCursor {
    /// Extracts the supplied cursor string, treating omitted and explicit `null` as `None`.
    fn into_pagination_cursor(self) -> Option<String>;
}

impl IntoPaginationCursor for String {
    fn into_pagination_cursor(self) -> Option<String> {
        Some(self)
    }
}

impl IntoPaginationCursor for &str {
    fn into_pagination_cursor(self) -> Option<String> {
        Some(self.to_owned())
    }
}

impl IntoPaginationCursor for Option<String> {
    fn into_pagination_cursor(self) -> Option<String> {
        self
    }
}

impl IntoPaginationCursor for Option<&str> {
    fn into_pagination_cursor(self) -> Option<String> {
        self.map(str::to_owned)
    }
}

impl IntoPaginationCursor for GraphQLInput<String> {
    fn into_pagination_cursor(self) -> Option<String> {
        match self {
            GraphQLInput::Undefined | GraphQLInput::Null => None,
            GraphQLInput::Value(value) => Some(value),
        }
    }
}

/// Builder for Relay Cursor Connections pagination arguments.
///
/// Accepts `GraphQLInput<T>`, `Option<T>`, or plain `T` so resolvers can pass
/// generated `Args` fields directly regardless of nullability or SDL defaults.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PaginationArgs {
    first: Option<i32>,
    after: Option<String>,
    last: Option<i32>,
    before: Option<String>,
}

impl PaginationArgs {
    /// Creates an empty pagination argument set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the `first` forward limit argument.
    pub fn first(mut self, first: impl IntoPaginationLimit) -> Self {
        self.first = first.into_pagination_limit();
        self
    }

    /// Sets the `after` forward cursor argument.
    pub fn after(mut self, after: impl IntoPaginationCursor) -> Self {
        self.after = after.into_pagination_cursor();
        self
    }

    /// Sets the `last` backward limit argument.
    pub fn last(mut self, last: impl IntoPaginationLimit) -> Self {
        self.last = last.into_pagination_limit();
        self
    }

    /// Sets the `before` backward cursor argument.
    pub fn before(mut self, before: impl IntoPaginationCursor) -> Self {
        self.before = before.into_pagination_cursor();
        self
    }

    /// Validates the arguments per Relay Cursor Connections section 4.4.
    ///
    /// Rejects negative `first` and `last` values. Passing both `first` and `last`
    /// is discouraged by the specification but not an error in `EdgesToReturn`;
    /// call [`ValidatedPagination::into_direction`] to enforce single-direction pagination.
    pub fn validate(self) -> Result<ValidatedPagination, RelayError> {
        let first = match self.first {
            Some(value) if value < 0 => {
                return Err(RelayError::NegativeLimit {
                    argument: "first",
                    value,
                });
            }
            Some(value) => Some(
                usize::try_from(value).map_err(|_| RelayError::NegativeLimit {
                    argument: "first",
                    value,
                })?,
            ),
            None => None,
        };

        let last = match self.last {
            Some(value) if value < 0 => {
                return Err(RelayError::NegativeLimit {
                    argument: "last",
                    value,
                });
            }
            Some(value) => Some(
                usize::try_from(value).map_err(|_| RelayError::NegativeLimit {
                    argument: "last",
                    value,
                })?,
            ),
            None => None,
        };

        Ok(ValidatedPagination {
            first,
            after: self.after,
            last,
            before: self.before,
        })
    }
}

/// Relay pagination arguments validated against the specification's non-negative bounds.
///
/// Implements `Hash` and `Eq` so it can be embedded directly in per-request
/// dataloader keys for nested paginated connections.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ValidatedPagination {
    first: Option<usize>,
    after: Option<String>,
    last: Option<usize>,
    before: Option<String>,
}

impl ValidatedPagination {
    /// Returns the validated non-negative `first` limit, if supplied.
    pub fn first(&self) -> Option<usize> {
        self.first
    }

    /// Returns the `after` cursor, if supplied.
    pub fn after(&self) -> Option<&str> {
        self.after.as_deref()
    }

    /// Returns the validated non-negative `last` limit, if supplied.
    pub fn last(&self) -> Option<usize> {
        self.last
    }

    /// Returns the `before` cursor, if supplied.
    pub fn before(&self) -> Option<&str> {
        self.before.as_deref()
    }

    /// Converts validated arguments into a strict single-direction [`Direction`].
    ///
    /// Rejects conflicting forward and backward combinations (`first` with `last`,
    /// `after` with `before`, `first` with `before`, and `last` with `after`) so
    /// single-direction database queries never silently drop a cursor or limit.
    /// When all four arguments are absent, defaults to `Direction::Forward`.
    pub fn into_direction(self) -> Result<Direction, RelayError> {
        if self.first.is_some() && self.last.is_some() {
            return Err(RelayError::ConflictingArguments {
                message: "cannot combine `first` and `last` in single-direction pagination",
            });
        }
        if self.after.is_some() && self.before.is_some() {
            return Err(RelayError::ConflictingArguments {
                message: "cannot combine `after` and `before` in single-direction pagination",
            });
        }
        if self.first.is_some() && self.before.is_some() {
            return Err(RelayError::ConflictingArguments {
                message: "cannot combine `first` and `before` in single-direction pagination",
            });
        }
        if self.last.is_some() && self.after.is_some() {
            return Err(RelayError::ConflictingArguments {
                message: "cannot combine `last` and `after` in single-direction pagination",
            });
        }

        if self.last.is_some() || self.before.is_some() {
            Ok(Direction::Backward {
                last: self.last,
                before: self.before,
            })
        } else {
            Ok(Direction::Forward {
                first: self.first,
                after: self.after,
            })
        }
    }
}

/// Single-direction Relay pagination parameters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Forward pagination using `first` and `after`.
    Forward {
        /// Maximum number of edges requested from the start.
        first: Option<usize>,
        /// Exclusive cursor before the first requested edge.
        after: Option<String>,
    },
    /// Backward pagination using `last` and `before`.
    Backward {
        /// Maximum number of edges requested from the end.
        last: Option<usize>,
        /// Exclusive cursor after the last requested edge.
        before: Option<String>,
    },
}

impl Direction {
    /// Returns `true` for [`Direction::Forward`].
    pub fn is_forward(&self) -> bool {
        matches!(self, Self::Forward { .. })
    }

    /// Returns `true` for [`Direction::Backward`].
    pub fn is_backward(&self) -> bool {
        matches!(self, Self::Backward { .. })
    }

    /// Returns the requested limit (`first` or `last`), if supplied.
    pub fn limit(&self) -> Option<usize> {
        match self {
            Self::Forward { first, .. } => *first,
            Self::Backward { last, .. } => *last,
        }
    }

    /// Returns the boundary cursor (`after` or `before`), if supplied.
    pub fn cursor(&self) -> Option<&str> {
        match self {
            Self::Forward { after, .. } => after.as_deref(),
            Self::Backward { before, .. } => before.as_deref(),
        }
    }

    /// Computes the clamped page size, using `default_limit` when omitted and capping at `max_limit`.
    pub fn effective_limit(&self, default_limit: usize, max_limit: usize) -> usize {
        self.limit().unwrap_or(default_limit).min(max_limit)
    }

    /// Computes `effective_limit(default_limit, max_limit) + 1` without overflowing.
    ///
    /// Use this as the `LIMIT` in keyset queries to detect whether another page exists.
    pub fn fetch_limit(&self, default_limit: usize, max_limit: usize) -> usize {
        self.effective_limit(default_limit, max_limit)
            .saturating_add(1)
    }
}

/// Application-defined opaque cursor encoding and decoding.
///
/// NecrassRs imposes no cursor format or encoding dependency; implement this trait
/// for your application's cursor type using plain strings, base64, hex, or any
/// custom representation.
pub trait Cursor: Sized {
    /// Encodes the cursor into an opaque string suitable for GraphQL responses.
    fn encode(&self) -> String;

    /// Decodes an opaque cursor string supplied by a client.
    fn decode(raw: &str) -> Result<Self, RelayError>;
}

/// Relay `PageInfo` metadata for a connection page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageInfo {
    /// Whether more edges exist prior to this page.
    pub has_previous_page: bool,
    /// Whether more edges exist following this page.
    pub has_next_page: bool,
    /// Cursor of the first edge in this page, if any.
    pub start_cursor: Option<String>,
    /// Cursor of the last edge in this page, if any.
    pub end_cursor: Option<String>,
}

impl PageInfo {
    /// Creates an empty `PageInfo` with both flags set to `false` and no cursors.
    pub fn empty() -> Self {
        Self {
            has_previous_page: false,
            has_next_page: false,
            start_cursor: None,
            end_cursor: None,
        }
    }

    /// Builds `PageInfo` for offset-based pagination.
    pub fn from_offset(
        offset: usize,
        returned_count: usize,
        total_count: usize,
        start_cursor: Option<String>,
        end_cursor: Option<String>,
    ) -> Self {
        Self {
            has_previous_page: offset > 0 && total_count > 0,
            has_next_page: offset.saturating_add(returned_count) < total_count,
            start_cursor,
            end_cursor,
        }
    }

    /// Builds `PageInfo` for keyset-based pagination using a `limit + 1` probe.
    ///
    /// Per Relay specification section 5.1, only the flag in the active pagination
    /// direction is derived from `has_extra`; the opposite flag defaults to `false`.
    /// Call [`PageInfo::with_has_previous_page`] or [`PageInfo::with_has_next_page`]
    /// when the application can efficiently determine the opposite flag.
    pub fn from_keyset(
        direction: &Direction,
        has_extra: bool,
        start_cursor: Option<String>,
        end_cursor: Option<String>,
    ) -> Self {
        let (has_previous_page, has_next_page) = match direction {
            Direction::Forward { .. } => (false, has_extra),
            Direction::Backward { .. } => (has_extra, false),
        };
        Self {
            has_previous_page,
            has_next_page,
            start_cursor,
            end_cursor,
        }
    }

    /// Overrides `has_previous_page`.
    pub fn with_has_previous_page(mut self, has_previous_page: bool) -> Self {
        self.has_previous_page = has_previous_page;
        self
    }

    /// Overrides `has_next_page`.
    pub fn with_has_next_page(mut self, has_next_page: bool) -> Self {
        self.has_next_page = has_next_page;
        self
    }
}

/// One edge inside a Relay [`Connection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge<Node> {
    /// Opaque cursor identifying this edge.
    pub cursor: String,
    /// The node value at the end of this edge.
    pub node: Node,
}

impl<Node> Edge<Node> {
    /// Creates an edge from a cursor string and node value.
    pub fn new(cursor: impl Into<String>, node: Node) -> Self {
        Self {
            cursor: cursor.into(),
            node,
        }
    }
}

/// Generic Relay connection result containing edges and [`PageInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection<Node> {
    /// Edges in the current page, always in forward order.
    pub edges: Vec<Edge<Node>>,
    /// Pagination metadata for this page.
    pub page_info: PageInfo,
}

impl<Node> Connection<Node> {
    /// Creates a connection from edges and explicit pagination flags.
    pub fn from_edges(
        edges: Vec<Edge<Node>>,
        has_previous_page: bool,
        has_next_page: bool,
    ) -> Self {
        let start_cursor = edges.first().map(|edge| edge.cursor.clone());
        let end_cursor = edges.last().map(|edge| edge.cursor.clone());
        Self {
            edges,
            page_info: PageInfo {
                has_previous_page,
                has_next_page,
                start_cursor,
                end_cursor,
            },
        }
    }

    /// Creates a connection from offset-based page edges and total item count.
    pub fn from_offset(edges: Vec<Edge<Node>>, offset: usize, total_count: usize) -> Self {
        let start_cursor = edges.first().map(|edge| edge.cursor.clone());
        let end_cursor = edges.last().map(|edge| edge.cursor.clone());
        let page_info =
            PageInfo::from_offset(offset, edges.len(), total_count, start_cursor, end_cursor);
        Self { edges, page_info }
    }

    /// Creates a connection from a `limit + 1` keyset query result.
    ///
    /// For [`Direction::Backward`], `edges` must be ordered closest-to-`before` first
    /// (descending) so truncating to `limit` keeps the edges nearest `before` and
    /// reversing restores forward edge order per Relay specification section 4.3.
    pub fn from_keyset(direction: &Direction, mut edges: Vec<Edge<Node>>, limit: usize) -> Self {
        let has_extra = edges.len() > limit;
        edges.truncate(limit);
        if direction.is_backward() {
            edges.reverse();
        }
        let start_cursor = edges.first().map(|edge| edge.cursor.clone());
        let end_cursor = edges.last().map(|edge| edge.cursor.clone());
        let page_info = PageInfo::from_keyset(direction, has_extra, start_cursor, end_cursor);
        Self { edges, page_info }
    }
}

/// Optional outer encoding hook for [`GlobalId`] (for example, base64).
///
/// NecrassRs does not depend on a base64 crate; applications can implement this
/// trait to wrap the canonical `TypeName:local_id` payload in any encoding.
pub trait GlobalIdCodec {
    /// Encodes the canonical `TypeName:local_id` string.
    fn encode_raw(&self, raw: &str) -> String;

    /// Decodes an encoded global ID back into the canonical `TypeName:local_id` string.
    fn decode_raw(&self, encoded: &str) -> Result<String, RelayError>;
}

/// A Relay Global Object Identification pair (`type_name` + `local_id`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalId {
    type_name: String,
    local_id: String,
}

impl GlobalId {
    /// Creates a validated global ID pair.
    ///
    /// Rejects empty type names or type names containing `:` so `TypeName:local_id`
    /// decoding remains unambiguous even when `local_id` itself contains `:`.
    pub fn new(
        type_name: impl Into<String>,
        local_id: impl Into<String>,
    ) -> Result<Self, RelayError> {
        let type_name = type_name.into();
        if type_name.is_empty() || type_name.contains(':') {
            return Err(RelayError::InvalidGlobalId(
                "type name must be non-empty and must not contain `:`".to_owned(),
            ));
        }
        Ok(Self {
            type_name,
            local_id: local_id.into(),
        })
    }

    /// Returns the GraphQL concrete object type name.
    pub fn type_name(&self) -> &str {
        &self.type_name
    }

    /// Returns the application-local identifier.
    pub fn local_id(&self) -> &str {
        &self.local_id
    }

    /// Consumes the global ID and returns `(type_name, local_id)`.
    pub fn into_parts(self) -> (String, String) {
        (self.type_name, self.local_id)
    }

    /// Encodes as canonical `TypeName:local_id`.
    pub fn encode(&self) -> String {
        format!("{}:{}", self.type_name, self.local_id)
    }

    /// Decodes a canonical `TypeName:local_id` string.
    pub fn decode(raw: &str) -> Result<Self, RelayError> {
        let Some((type_name, local_id)) = raw.split_once(':') else {
            return Err(RelayError::InvalidGlobalId(
                "expected `<TypeName>:<local_id>`".to_owned(),
            ));
        };
        Self::new(type_name, local_id)
    }

    /// Encodes into a GraphQL [`Id`] using canonical `TypeName:local_id`.
    pub fn to_id(&self) -> Id {
        Id::from(self.encode())
    }

    /// Decodes a GraphQL [`Id`] encoded with canonical `TypeName:local_id`.
    pub fn from_id(id: &Id) -> Result<Self, RelayError> {
        Self::decode(id.as_str())
    }

    /// Encodes into a GraphQL [`Id`] using a custom [`GlobalIdCodec`].
    pub fn encode_with(&self, codec: &impl GlobalIdCodec) -> Id {
        Id::from(codec.encode_raw(&self.encode()))
    }

    /// Decodes a GraphQL [`Id`] using a custom [`GlobalIdCodec`].
    pub fn decode_with(id: &Id, codec: &impl GlobalIdCodec) -> Result<Self, RelayError> {
        let raw = codec.decode_raw(id.as_str())?;
        Self::decode(&raw)
    }
}

impl From<&GlobalId> for Id {
    fn from(value: &GlobalId) -> Self {
        value.to_id()
    }
}

impl From<GlobalId> for Id {
    fn from(value: GlobalId) -> Self {
        value.to_id()
    }
}

impl TryFrom<&Id> for GlobalId {
    type Error = RelayError;

    fn try_from(value: &Id) -> Result<Self, Self::Error> {
        Self::from_id(value)
    }
}

impl TryFrom<Id> for GlobalId {
    type Error = RelayError;

    fn try_from(value: Id) -> Result<Self, Self::Error> {
        Self::from_id(&value)
    }
}
