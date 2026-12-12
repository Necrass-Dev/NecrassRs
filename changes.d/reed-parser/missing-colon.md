 -  Fixed a variable definition or an input value definition without a colon,
    such as `$a Int` or `a Int`, reporting `expected a Name` and ending the
    enclosing definition early. It now reports a single `expected COLON, got
    Int` error and parses the type, default value, and directives that follow.
    [[#132]]

[#132]: https://github.com/Necrass-Dev/NecrassRs/issues/132
