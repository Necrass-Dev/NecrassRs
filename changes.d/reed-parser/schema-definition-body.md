 -  Changed the parser to require braces with at least one root operation
    type on a schema definition, and at least one root operation type inside
    braces on a schema extension, as GraphQL September 2026 requires.
    `schema @d` and `extend schema @d { }` are now syntax errors.  Add the
    root operation types to the schema definition, as in
    `schema @d { query: Query }`, or drop the empty braces, as in
    `extend schema @d`.  This is a breaking change.  [[#107]]
