 -  Fixed a deeply nested variable overflowing the stack and aborting the
    process. Variable coercion had no depth bound, so an application passing
    a variable nested tens of thousands of levels with
    `Request::with_variables` crashed. The new
    `ExecutionOptions::variable_depth_limit` bounds how many arrays and
    objects a variable value may nest, including inside custom scalar values,
    with a default of 128; a deeper value fails as a request error before any
    resolver runs. The maintained adapters cannot parse a deeper variable, so
    the default rejects no HTTP request. Existing exhaustive
    `ExecutionOptions` struct literals must add the field or use
    `..Default::default()`. [GHSA-cqjm-xhf9-q2m4]

[GHSA-cqjm-xhf9-q2m4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cqjm-xhf9-q2m4
