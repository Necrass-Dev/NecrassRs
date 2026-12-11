 -  Fixed `Parser::parse_type` panicking instead of returning a syntax tree
    with errors when the input does not start with a type, such as an empty
    string, leading whitespace, a non-type token, or a lexer error before the
    first token, and when the token limit stops lexing before the first token.
    The returned tree now reports the syntax error and has a `NamedType` root
    without a name. `reed_compiler::Parser::parse_type` and
    `reed_compiler::schema::Type::parse` now return these errors as
    diagnostics instead of panicking.
    [GHSA-q238-m36q-g6cc]

[GHSA-q238-m36q-g6cc]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-q238-m36q-g6cc
