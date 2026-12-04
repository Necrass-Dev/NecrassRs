 -  Fixed a request occupying an async worker and a large amount of memory
    during validation when it spread a fragment under many parent fields.
    With default `ExecutionOptions` and on any schema with introspection
    enabled, a valid request of about 64 KB that spread a 3,700-field
    fragment under 800 parents took about 200 ms and 220 MB of memory, and
    concurrent requests multiplied the memory. Such a request now fails as a
    request error with the validation work limit message within a few
    milliseconds. Applications whose documents spread a large fragment under
    many parent fields that also select fields of their own, or select one
    response name many times on an interface and on many of its object
    types, may need a larger `validation_work_multiplier`; for example, a
    document that spreads a 50-field fragment under 50 parents that each
    select `id` exceeds the default of 8. [GHSA-g289-j9xw-mvmg]

[GHSA-g289-j9xw-mvmg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-g289-j9xw-mvmg
