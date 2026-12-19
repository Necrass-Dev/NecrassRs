 -  `validation::ValidationOptions` is now non-exhaustive and has a setter
    for each field, so later releases can add options without breaking
    existing code. Outside the crate, a struct expression no longer compiles,
    even one that ends in `..Default::default()`, and destructuring needs
    `..`. Replace
    `ValidationOptions { work_multiplier: 16, ..Default::default() }` with
    `ValidationOptions::default().work_multiplier(16)`. Fields stay public,
    so reading options is unchanged. The setters are not `const fn`.
    [[#119]]
