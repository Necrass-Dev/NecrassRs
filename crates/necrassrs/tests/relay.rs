use necrassrs::relay::{
    Connection, Cursor, Direction, Edge, GlobalId, GlobalIdCodec, PageInfo, PaginationArgs,
    RelayError,
};
use necrassrs::{GraphQLInput, Id, ResolverError};
use std::collections::HashMap;

#[test]
fn pagination_rejects_negative_first_and_last() {
    assert_eq!(
        PaginationArgs::new().first(-1).validate(),
        Err(RelayError::NegativeLimit {
            argument: "first",
            value: -1,
        })
    );
    assert_eq!(
        PaginationArgs::new().last(i32::MIN).validate(),
        Err(RelayError::NegativeLimit {
            argument: "last",
            value: i32::MIN,
        })
    );

    let resolver_err: ResolverError = PaginationArgs::new()
        .first(-5)
        .validate()
        .unwrap_err()
        .into();
    assert!(resolver_err.message().contains("first"));
    assert!(resolver_err.message().contains("-5"));
}

#[test]
fn pagination_accepts_zero_and_three_state_inputs() {
    let validated = PaginationArgs::new()
        .first(GraphQLInput::Value(0))
        .after(GraphQLInput::Null)
        .last(GraphQLInput::Undefined)
        .before(GraphQLInput::Undefined)
        .validate()
        .expect("zero is a valid non-negative limit");

    assert_eq!(validated.first(), Some(0));
    assert_eq!(validated.after(), None);
    assert_eq!(validated.last(), None);
    assert_eq!(validated.before(), None);

    let direction = validated.into_direction().expect("valid forward direction");
    assert_eq!(
        direction,
        Direction::Forward {
            first: Some(0),
            after: None,
        }
    );
    assert_eq!(direction.effective_limit(20, 100), 0);
    assert_eq!(direction.fetch_limit(20, 100), 1);
}

#[test]
fn pagination_validate_allows_first_and_last_but_into_direction_rejects_conflicts() {
    let both = PaginationArgs::new()
        .first(10)
        .last(5)
        .validate()
        .expect("spec 4.4 discourages but does not forbid first+last");
    assert_eq!(both.first(), Some(10));
    assert_eq!(both.last(), Some(5));
    assert!(matches!(
        both.into_direction(),
        Err(RelayError::ConflictingArguments { .. })
    ));

    let first_before = PaginationArgs::new()
        .first(10)
        .before("cursor-1")
        .validate()
        .unwrap();
    assert!(matches!(
        first_before.into_direction(),
        Err(RelayError::ConflictingArguments { .. })
    ));

    let last_after = PaginationArgs::new()
        .last(10)
        .after("cursor-1")
        .validate()
        .unwrap();
    assert!(matches!(
        last_after.into_direction(),
        Err(RelayError::ConflictingArguments { .. })
    ));

    let after_before = PaginationArgs::new()
        .after("cursor-1")
        .before("cursor-2")
        .validate()
        .unwrap();
    assert!(matches!(
        after_before.into_direction(),
        Err(RelayError::ConflictingArguments { .. })
    ));
}

#[test]
fn pagination_defaults_unbounded_to_forward_and_clamps_limits_safely() {
    let unbounded = PaginationArgs::new()
        .validate()
        .unwrap()
        .into_direction()
        .unwrap();
    assert_eq!(
        unbounded,
        Direction::Forward {
            first: None,
            after: None,
        }
    );
    assert_eq!(unbounded.effective_limit(20, 100), 20);
    assert_eq!(unbounded.fetch_limit(20, 100), 21);

    let huge = PaginationArgs::new()
        .first(i32::MAX)
        .validate()
        .unwrap()
        .into_direction()
        .unwrap();
    assert_eq!(huge.effective_limit(20, 100), 100);
    assert_eq!(huge.fetch_limit(20, 100), 101);
    assert_eq!(huge.fetch_limit(20, usize::MAX), (i32::MAX as usize) + 1);
}

#[test]
fn validated_pagination_and_direction_work_as_loader_keys() {
    let d1 = PaginationArgs::new()
        .first(5)
        .after("c1")
        .validate()
        .unwrap()
        .into_direction()
        .unwrap();
    let d2 = PaginationArgs::new()
        .first(Some(5))
        .after(Some("c1"))
        .validate()
        .unwrap()
        .into_direction()
        .unwrap();

    let mut map = HashMap::new();
    map.insert(("user-1", d1), 42);
    assert_eq!(map.get(&("user-1", d2)), Some(&42));
}

#[test]
fn page_info_and_connection_offset_pagination() {
    let empty = PageInfo::from_offset(0, 0, 0, None, None);
    assert_eq!(empty, PageInfo::empty());

    let empty_past_end = PageInfo::from_offset(10, 0, 0, None, None);
    assert!(!empty_past_end.has_previous_page);
    assert!(!empty_past_end.has_next_page);

    let middle = Connection::from_offset(vec![Edge::new("c2", "b"), Edge::new("c3", "c")], 1, 4);
    assert!(middle.page_info.has_previous_page);
    assert!(middle.page_info.has_next_page);
    assert_eq!(middle.page_info.start_cursor.as_deref(), Some("c2"));
    assert_eq!(middle.page_info.end_cursor.as_deref(), Some("c3"));

    let last = Connection::from_offset(vec![Edge::new("c4", "d")], 3, 4);
    assert!(last.page_info.has_previous_page);
    assert!(!last.page_info.has_next_page);
}

#[test]
fn connection_keyset_forward_backward_and_zero_limit() {
    let forward = Direction::Forward {
        first: Some(2),
        after: None,
    };
    let conn = Connection::from_keyset(
        &forward,
        vec![Edge::new("c1", 1), Edge::new("c2", 2), Edge::new("c3", 3)],
        2,
    );
    assert_eq!(conn.edges, vec![Edge::new("c1", 1), Edge::new("c2", 2)]);
    assert!(!conn.page_info.has_previous_page);
    assert!(conn.page_info.has_next_page);
    assert_eq!(conn.page_info.start_cursor.as_deref(), Some("c1"));
    assert_eq!(conn.page_info.end_cursor.as_deref(), Some("c2"));

    // Backward query fetches descending (closest to `before` first) with limit + 1.
    let backward = Direction::Backward {
        last: Some(2),
        before: Some("c5".to_owned()),
    };
    let back_conn = Connection::from_keyset(
        &backward,
        vec![Edge::new("c4", 4), Edge::new("c3", 3), Edge::new("c2", 2)],
        2,
    );
    // Restores forward edge order per spec 4.3.
    assert_eq!(
        back_conn.edges,
        vec![Edge::new("c3", 3), Edge::new("c4", 4)]
    );
    assert!(back_conn.page_info.has_previous_page);
    assert!(!back_conn.page_info.has_next_page);
    assert_eq!(back_conn.page_info.start_cursor.as_deref(), Some("c3"));
    assert_eq!(back_conn.page_info.end_cursor.as_deref(), Some("c4"));

    // Zero limit with 1 extra row reports has_next_page = true and empty edges.
    let zero_forward = Direction::Forward {
        first: Some(0),
        after: None,
    };
    let zero_conn = Connection::from_keyset(&zero_forward, vec![Edge::new("c1", 1)], 0);
    assert!(zero_conn.edges.is_empty());
    assert!(zero_conn.page_info.has_next_page);
    assert_eq!(zero_conn.page_info.start_cursor, None);
    assert_eq!(zero_conn.page_info.end_cursor, None);
}

#[test]
fn cursor_trait_round_trips_and_reports_errors() {
    #[derive(Debug, PartialEq, Eq)]
    struct NumericCursor(u64);

    impl Cursor for NumericCursor {
        fn encode(&self) -> String {
            format!("cursor:{}", self.0)
        }

        fn decode(raw: &str) -> Result<Self, RelayError> {
            let digits = raw
                .strip_prefix("cursor:")
                .ok_or_else(|| RelayError::InvalidCursor("missing prefix".to_owned()))?;
            let value = digits
                .parse::<u64>()
                .map_err(|err| RelayError::InvalidCursor(err.to_string()))?;
            Ok(Self(value))
        }
    }

    let encoded = NumericCursor(99).encode();
    assert_eq!(encoded, "cursor:99");
    assert_eq!(NumericCursor::decode(&encoded), Ok(NumericCursor(99)));
    assert!(matches!(
        NumericCursor::decode("bad"),
        Err(RelayError::InvalidCursor(_))
    ));
}

#[test]
fn global_id_round_trips_preserves_colons_and_supports_custom_codecs() {
    let gid = GlobalId::new("User", "tenant:42").unwrap();
    assert_eq!(gid.type_name(), "User");
    assert_eq!(gid.local_id(), "tenant:42");

    let id: Id = gid.clone().into();
    assert_eq!(id.as_str(), "User:tenant:42");
    assert_eq!(GlobalId::try_from(&id), Ok(gid.clone()));

    assert!(matches!(
        GlobalId::new("", "42"),
        Err(RelayError::InvalidGlobalId(_))
    ));
    assert!(matches!(
        GlobalId::new("Bad:Type", "42"),
        Err(RelayError::InvalidGlobalId(_))
    ));
    assert!(matches!(
        GlobalId::decode("no-colon"),
        Err(RelayError::InvalidGlobalId(_))
    ));
    assert!(matches!(
        GlobalId::decode(":42"),
        Err(RelayError::InvalidGlobalId(_))
    ));

    struct PrefixCodec;
    impl GlobalIdCodec for PrefixCodec {
        fn encode_raw(&self, raw: &str) -> String {
            format!("v1/{raw}")
        }

        fn decode_raw(&self, encoded: &str) -> Result<String, RelayError> {
            encoded
                .strip_prefix("v1/")
                .map(str::to_owned)
                .ok_or_else(|| RelayError::InvalidGlobalId("missing v1 prefix".to_owned()))
        }
    }

    let encoded_id = gid.encode_with(&PrefixCodec);
    assert_eq!(encoded_id.as_str(), "v1/User:tenant:42");
    assert_eq!(GlobalId::decode_with(&encoded_id, &PrefixCodec), Ok(gid));
    assert!(matches!(
        GlobalId::decode_with(&Id::from("bad"), &PrefixCodec),
        Err(RelayError::InvalidGlobalId(_))
    ));
}
