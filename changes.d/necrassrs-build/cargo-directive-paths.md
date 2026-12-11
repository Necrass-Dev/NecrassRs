 -  Fixed a line feed in a schema file or directory name injecting Cargo build
    script instructions, such as `cargo::rustc-cfg`, `cargo::rustc-env`, or
    `cargo::rustc-link-arg`, into the consuming package's build. `build` now
    fails with an `InvalidInput` I/O error before emitting any
    `cargo::rerun-if-changed` directive when a discovered schema path, the
    schema directory, or a resolver source path contains a line feed or
    carriage return. Error messages now escape these characters in paths.
    [GHSA-rjpg-79xx-pjh4]

[GHSA-rjpg-79xx-pjh4]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-rjpg-79xx-pjh4
