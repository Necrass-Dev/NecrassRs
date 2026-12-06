---
priority: -10
---
 -  Fixed a `Float` argument reaching the resolver as a double next to the
    written number, whether it was a literal or a variable; for example,
    `9007199254740991.0` arrived as `9007199254740990.0`. Float inputs now
    round to the nearest double. This enables the `serde_json`
    `float_roundtrip` feature, which Cargo feature unification applies to
    every use of `serde_json` in the application; `serde_json` documents it as
    roughly twice as slow at parsing floats. [[#121]]

[#121]: https://github.com/Necrass-Dev/NecrassRs/issues/121
