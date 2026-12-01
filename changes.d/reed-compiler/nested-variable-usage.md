 -  Fixed validation accepting a variable whose type does not fit where it is
    used inside an input object field, a list item, or a directive argument.
    Only the named type was compared there, so a document passing a `[Int]`
    variable to an `Int!` input object field, or a nullable variable to a
    non-null input object field without a default value, was valid and its
    value reached execution unchanged. These positions now follow the same
    variable usage rule as arguments, so such documents fail validation; a
    nullable variable may still be used where the enclosing input object field
    declares a default value. A variable whose default value is `null` no
    longer counts as having a default value when it is used in a non-null
    position. The diagnostic for a disallowed variable now reads "cannot be
    used where `T` is expected in `name`", naming the enclosing argument or
    input object field for a list item; its GraphQL.js-compatible JSON message
    is unchanged. [GHSA-gh8w-x2cx-wjx9]

[GHSA-gh8w-x2cx-wjx9]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-gh8w-x2cx-wjx9
