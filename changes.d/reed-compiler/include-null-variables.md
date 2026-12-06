 -  Fixed introspection execution including a field under
    `@include(if: $variable)` when the variable's value is null. The field
    is now excluded, as GraphQL September 2026 requires, and
    `@skip(if: $variable)` with a null value still keeps it. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
