 -  Fixed variable coercion building unbounded values from input object
    default values. A missing input object field is filled from its default
    value, recursively, so a `{}` variable for a type with branching or long
    default chains could expand into gigabytes of values or nest deep enough to
    exhaust the call stack. Added `request::VariableCoercionLimits` and
    `request::coerce_variable_values_with_limits()` to bound the depth and the
    work of coerced values; work approximates the bytes the values occupy.
    `coerce_variable_values()` and
    `coerce_variable_values_with_depth_limit()` now apply a default work
    limit of 64 MiB, and the depth limit now also counts nesting filled in from
    default values. Coercion stops with a request error as soon as a limit is
    exceeded. [GHSA-pcw7-6hm5-vf8f]

[GHSA-pcw7-6hm5-vf8f]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-pcw7-6hm5-vf8f
