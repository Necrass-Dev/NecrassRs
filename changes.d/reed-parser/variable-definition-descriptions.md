 -  Added parsing of a description before a variable definition, such as
    `query Q("d" $x: Int)`, as GraphQL September 2026 allows. The
    description is a `DESCRIPTION` child of the `VARIABLE_DEFINITION` node.
    [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
