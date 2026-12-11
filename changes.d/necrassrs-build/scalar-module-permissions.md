 -  Fixed resolver synchronization dropping restrictive file permissions when
    it moves the custom scalar module to a new path, such as from
    `scalars.rs` to `_scalars.rs` after the schema adds a scalar named
    `scalars`. The new file was created with the process's default mode, so a
    module kept at `0600` could become readable by other local users. The
    moved module now keeps the original file's permissions, and a file
    restored by rollback after a failed synchronization keeps its original
    permissions as well. Staging files are created no more permissive than
    their final mode on Unix.
    [GHSA-76qw-7c6f-rjvh]

[GHSA-76qw-7c6f-rjvh]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-76qw-7c6f-rjvh
