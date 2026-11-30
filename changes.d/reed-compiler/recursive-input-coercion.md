 -  Fixed variable coercion copying an input object's whole subtree again at
    every level of a recursive input type. A variable that nested a large list
    about 120 input objects deep could make a 2 MB request use more than 8 GB
    of memory before execution started; each supplied value is now coerced
    once, so coercion work grows linearly with the variable's size. Coerced
    objects keep the supplied key order with defaults appended, as before.
    [GHSA-6qq4-4fc2-69v4]

[GHSA-6qq4-4fc2-69v4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-6qq4-4fc2-69v4
