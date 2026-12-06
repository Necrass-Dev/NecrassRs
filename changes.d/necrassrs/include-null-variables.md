---
priority: -10
---
 -  Fixed `@include(if: $variable)` including the field when the variable's
    value is null. A null value is not `true`, so the field is now excluded,
    as GraphQL September 2026 requires; `@skip(if: $variable)` with a null
    value still keeps the field. A null reaches execution only when a
    request sends `null` for a variable that has a default value, such as
    `$show: Boolean = true`, so responses to those requests change.
    [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
