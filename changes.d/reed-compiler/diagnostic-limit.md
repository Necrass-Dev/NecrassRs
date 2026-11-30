 -  Added `ValidationOptions::diagnostic_limit` and
    `Parser::diagnostic_limit`, which bound the diagnostics reported for one
    document. Excess diagnostics are discarded as they are found and the last
    reported diagnostic says that further errors were omitted; diagnostics
    for exceeded parser or validation limits are kept in place of other
    diagnostics. Validation with `ValidationOptions`, including
    `ExecutableDocument::parse_and_validate` and `validate`, now applies
    `validation::DEFAULT_DIAGNOSTIC_LIMIT`, 100 diagnostics, by default;
    previously every diagnostic was kept, so a document repeating an unknown
    field produced one diagnostic per repetition. `Parser` applies no limit
    unless one is set. Existing exhaustive `ValidationOptions` struct
    literals must add this field or use `..Default::default()`.
    [GHSA-2q5f-w9jv-ghvg]

[GHSA-2q5f-w9jv-ghvg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-2q5f-w9jv-ghvg
