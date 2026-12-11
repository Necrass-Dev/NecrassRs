 -  Fixed resolver synchronization following a symbolic link in an ancestor
    directory of a nested resolver module. A link such as `src/resolvers/a`
    combined with inline modules like `mod a { mod b { mod c; } }` let `build`
    read and rewrite a Rust file outside the project, because only the
    immediate parent directory and the file itself were checked. Every
    directory between `src/` and a resolver source file must now be a real
    directory, and `build` fails with an `InvalidInput` I/O error before
    reading or writing when any of them is a symbolic link.
    [GHSA-mxj9-rq9j-mw6c]

[GHSA-mxj9-rq9j-mw6c]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-mxj9-rq9j-mw6c
