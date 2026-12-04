 -  Fixed result coercion errors exposing the value a resolver returned. When
    a resolver returned a value that did not fit a field's enum or built-in
    scalar type, the field error message included the whole value, so a
    resolver mistakenly returning an internal record for an `ID` field sent
    that record to the client. These messages now name only the expected type
    and the kind of the returned value, such as "resolver returned an object,
    expected ID". A string outside an enum now reads "resolver returned a
    string that is not a value of enum `T`", and an out-of-range integer
    reads "resolver returned an integer which overflows Int".
    [GHSA-cv3q-6wcv-f94f]

[GHSA-cv3q-6wcv-f94f]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cv3q-6wcv-f94f
