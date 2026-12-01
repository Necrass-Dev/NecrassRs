 -  Fixed a resolver receiving an argument value of the wrong shape. A
    variable used inside an input object field or a list item was checked
    only by its named type, so a request such as
    `query($x: [Int]) { inp(v: {req: $x}) }` against an `Int!` field
    passed `{"req": [1, 2]}` to the resolver. Such requests now fail as
    request errors before any resolver runs. A request that used a nullable
    variable for a non-null input object field without a default value, and
    previously failed only when the variable was null, is now rejected even
    when the variable is set. [GHSA-gh8w-x2cx-wjx9]

[GHSA-gh8w-x2cx-wjx9]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-gh8w-x2cx-wjx9
