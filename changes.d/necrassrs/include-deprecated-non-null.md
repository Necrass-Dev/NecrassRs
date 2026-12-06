---
priority: -10
---
 -  Fixed requests that pass `null` to `includeDeprecated` on
    `__Type.enumValues`, `__Type.inputFields`, `__Field.args`, or
    `__Directive.args`. Validation now rejects them, as it already did for
    `__Type.fields` and `__Schema.directives`, and introspection reports
    these arguments as `Boolean!`. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
