 -  The starter's `src/options.rs` now starts from
    `ExecutionOptions::default()` and calls a setter for every option, so it
    keeps compiling when later releases add options. A project created by an
    earlier `necrass init` must rewrite its `src/options.rs` this way when
    upgrading, turning each `field: value,` line into `.field(value)`.
    [[#119]]
