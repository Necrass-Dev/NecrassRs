 -  Fixed `Float` input coercion producing a double next to the written
    number, for variables and for literals; for example,
    `9007199254740991.0` became `9007199254740990.0`. reed-compiler now
    enables the `serde_json` `float_roundtrip` feature, which Cargo feature
    unification applies to every use of `serde_json` in the build; `serde_json`
    documents it as roughly twice as slow at parsing floats. [[#121]]

[#121]: https://github.com/Necrass-Dev/NecrassRs/issues/121
