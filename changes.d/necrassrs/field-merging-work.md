 -  Fixed a request spending time quadratic in its document size during
    validation. A request of about 35 KB that selected one field twice with
    wide object arguments in a fragment spread under many parents occupied an
    async worker for about half a second before it was rejected, with default
    `ExecutionOptions` and on any schema. Validation now takes time
    proportional to the arguments, and `validation_work_multiplier` also
    bounds the argument comparisons of fields that share a response name.
    A request that selected one field twice with list arguments of different
    lengths, such as `{ f(a: [1]) f(a: [1, 2]) }`, was executed with only
    one of the argument values; it now fails as a request error.
    [GHSA-mggw-r98c-gpjh]

[GHSA-mggw-r98c-gpjh]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-mggw-r98c-gpjh
