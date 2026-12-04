- Fixed field-merging validation spending time and memory proportional to
    the number of parent fields times the size of a fragment spread under
    them. The fragment was expanded again for every parent, and every
    expansion was kept until validation ended, so a valid document of about
    80 KB that spread a 3,000-field fragment under 3,000 parents, each
    selecting one field of its own, took about half a second and 600 MB of
    memory to validate. Parents that select only the same fragment spreads
    now share one expansion of the fragment. Validation against a schema
    also counts the selections that field merging visits against the
    validation work limit of `ValidationOptions`, together with its argument
    comparisons, so a document that spreads a large fragment under many
    parents that select fields of their own now fails validation with the
    work limit error. Such documents may need a larger `work_multiplier`.
    [GHSA-g289-j9xw-mvmg]

[GHSA-g289-j9xw-mvmg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-g289-j9xw-mvmg
