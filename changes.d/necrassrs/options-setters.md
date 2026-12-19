 -  `ExecutionOptions` is now non-exhaustive and has a setter for every
    field, so later releases can add options without breaking existing code.
    Outside the crate, a struct expression no longer compiles, even one that
    ends in `..Default::default()`, and destructuring needs `..`. Replace
    `ExecutionOptions { introspection: false, ..Default::default() }` with
    `ExecutionOptions::default().introspection(false)`. Fields stay public,
    so reading options is unchanged. The setters are not `const fn`; build
    options in a function or a `std::sync::LazyLock` instead of a `const`
    item. [[#119]]
