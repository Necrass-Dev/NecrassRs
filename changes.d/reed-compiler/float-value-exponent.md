 -  Fixed `FloatValue` deserialization accepting text with an empty exponent,
    such as `"1e"` or `"1.5E+"`, which made `FloatValue::try_to_f64`,
    `Value::to_f64`, and validation of `Float` arguments panic in debug builds.
    Deserialization now rejects such text, and `try_to_f64` returns
    `FloatOverflowError` for any text that does not parse as `f64` instead of
    asserting.
    [GHSA-7xc2-5q76-27p2]

[GHSA-7xc2-5q76-27p2]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-7xc2-5q76-27p2
