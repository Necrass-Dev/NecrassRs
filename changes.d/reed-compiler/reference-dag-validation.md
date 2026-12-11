 -  Fixed schema validation taking time exponential in the schema size when
    input objects or directive definitions reference shared types along many
    paths without forming a cycle. A few dozen input objects whose fields
    reference the next one twice, or directives whose arguments use a scalar
    that applies the previous directive, could keep
    `Schema::parse_and_validate` busy for minutes, and far longer with more
    references per type. Input object cycles are now decided once per schema,
    and directive cycle checks enter each referenced type and directive once.
    The depth limit for input objects now measures the shallowest finite value,
    so a `@oneOf` input object is measured through its shallowest alternative.
    [GHSA-p5c9-r4vx-wfj7]

[GHSA-p5c9-r4vx-wfj7]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-p5c9-r4vx-wfj7
