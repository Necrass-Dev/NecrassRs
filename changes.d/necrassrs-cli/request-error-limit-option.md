 -  The starter's `src/options.rs` now sets
    `ExecutionOptions::request_error_limit` to its default of 100.
    Starters created by earlier versions fail to compile against this
    release until the field is added. [GHSA-2q5f-w9jv-ghvg]

[GHSA-2q5f-w9jv-ghvg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-2q5f-w9jv-ghvg
