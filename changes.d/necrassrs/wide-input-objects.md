 -  Fixed requests with wide input objects spending time quadratic in the
    object width before any resolver runs. Coercing an input object literal
    argument, and checking an input object variable against its literal form,
    scanned the supplied object once per schema field, so a 2 MiB variable
    list of wide objects could take hundreds of milliseconds. Both steps now
    index the supplied fields and take linear time. Coerced argument values
    are unchanged. [GHSA-cwjw-cc92-2qwf]

[GHSA-cwjw-cc92-2qwf]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cwjw-cc92-2qwf
