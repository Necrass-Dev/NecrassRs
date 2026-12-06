 -  Added `Request::with_mutations_allowed` and
    `Response::is_mutation_not_allowed`. A request that disallows mutations is
    parsed and validated as usual, and a selected mutation is then rejected
    with a request error before variables are coerced or a resolver runs.
    HTTP adapters disallow mutations for GET requests. [[#98]]
 -  Deprecated `Request::operation_type`. It parses the document again with
    the default parser settings instead of the `ExecutionOptions` used for
    execution, so its answer can differ from what execution selects. Use
    `Request::with_mutations_allowed` to keep a request from executing a
    mutation. [[#98]]

[#98]: https://github.com/Necrass-Dev/NecrassRs/issues/98
