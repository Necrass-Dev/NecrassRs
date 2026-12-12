 -  Fixed `OperationMap::get` and `OperationMap::get_mut` reporting an
    ambiguous request when the document contains no operation and no
    operation name is given. They now return `Must provide an operation.`,
    the message graphql-js uses. [[#132]]

[#132]: https://github.com/Necrass-Dev/NecrassRs/issues/132
