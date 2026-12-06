 -  Fixed requests failing with a syntax error when a comma followed an
    alias name, a `...` spread, an operation description, or `extend`, or
    when a variable definition had a description. These requests now
    parse as GraphQL September 2026 requires; a variable description has
    no effect on execution. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
