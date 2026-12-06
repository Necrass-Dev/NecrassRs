 -  Fixed the `includeDeprecated` argument of `__Type.enumValues`,
    `__Type.inputFields`, `__Field.args`, and `__Directive.args`, which was a
    nullable `Boolean`. All six `includeDeprecated` arguments are now
    `Boolean! = false` as GraphQL September 2026 specifies, so validation
    rejects an explicit `null` and introspection reports the argument as
    non-null. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
