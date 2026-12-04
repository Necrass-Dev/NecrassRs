 -  Fixed validation spending time quadratic in the size of an input object
    literal. Checking a literal against its input object type, and comparing
    object arguments of fields merged under the same response name, scanned
    the whole object once per field, so a wide object literal took tens of
    milliseconds at the default token limit and grew quadratically as the
    limit was raised. Validation now indexes object fields and takes linear
    time. Validation results and diagnostics are unchanged.
    [GHSA-cwjw-cc92-2qwf]

[GHSA-cwjw-cc92-2qwf]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cwjw-cc92-2qwf
