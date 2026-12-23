 -  Changed schema coordinate lookup methods in `coordinate` to return
    `Ok(None)` (or `None` for `TypeCoordinate::lookup` and
    `DirectiveCoordinate::lookup`) when the leaf schema element does not
    exist, matching GraphQL September 2026.  `SchemaLookupError` now reports
    a missing non-leaf directive as `MissingDirective`, reports a non-object/
    non-interface type on `FieldArgumentCoordinate::lookup` as `InvalidType`,
    and removes the unreachable `MissingArgument` and
    `InvalidArgumentAttribute` variants.  Update callers of `lookup*` methods
    to handle `Option` and any matches on the removed error variants.  This
    is a breaking change.  [[#139]]
