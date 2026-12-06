 -  Changed `coerce_variable_values` to accept any integer for a `Float`
    variable and round it to the nearest double. Integers from
    9007199254740991 (2^53 − 1) upward, including `i64::MAX`, were
    rejected. Only a value that overflows to infinity is rejected now.
    [[#106], [#122]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
[#122]: https://github.com/Necrass-Dev/NecrassRs/issues/122
