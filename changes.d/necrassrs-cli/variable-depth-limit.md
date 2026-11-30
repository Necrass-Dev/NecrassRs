 -  The starter's `src/options.rs` now lists
    `ExecutionOptions::variable_depth_limit`. Projects created by an earlier
    version must add `variable_depth_limit: 128` to their `src/options.rs`
    when upgrading. [GHSA-cqjm-xhf9-q2m4]

[GHSA-cqjm-xhf9-q2m4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-cqjm-xhf9-q2m4
