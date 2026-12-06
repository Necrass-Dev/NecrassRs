 -  Fixed `Float` variables rejecting integers from 9007199254740991
    (2^53 − 1) upward. Any integer now rounds to the nearest double, as
    `Float` literals already did, and only a value that overflows to
    infinity is rejected. [[#106], [#122]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
[#122]: https://github.com/Necrass-Dev/NecrassRs/issues/122
