 -  Fixed validation spending time quadratic in the document size when
    checking that fields can merge. A fragment spread under many parents
    repeated the comparison of its fields' arguments, and the hashing of its
    fields, once for each parent, so a document of about 35 KB with wide
    object arguments spent about half a second of CPU in validation, even
    when its arguments were not defined by the schema. Each pair of fields
    with arguments is now compared once. Validation against a schema also
    counts these argument comparisons against the validation work limit of
    `ValidationOptions`, separately from the existing count, so a document
    whose many distinct field pairs repeat large arguments fails validation
    with the work limit error. A conflict between fields with arguments in a
    fragment spread under several parents is now reported once instead of
    once per parent. [GHSA-mggw-r98c-gpjh]

 -  Fixed field merging treating list argument values of different lengths
    as equal when the shorter list matched the beginning of the longer one.
    A document such as `{ f(a: [1]) f(a: [1, 2]) }` passed validation; it now
    fails with a conflicting field arguments error. [GHSA-mggw-r98c-gpjh]

[GHSA-mggw-r98c-gpjh]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-mggw-r98c-gpjh
