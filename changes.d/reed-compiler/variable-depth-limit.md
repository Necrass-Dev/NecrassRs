 -  Fixed `request::coerce_variable_values` overflowing the stack on a deeply
    nested variable. It now rejects a variable value that nests more than
    `request::DEFAULT_VARIABLE_DEPTH_LIMIT`, 128, arrays and objects with a
    request error before coercion. The new
    `request::coerce_variable_values_with_depth_limit` takes another limit.
    `Execution` with raw variable values applies the default limit as well.
    [GHSA-cqjm-xhf9-q2m4]

[GHSA-cqjm-xhf9-q2m4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cqjm-xhf9-q2m4
