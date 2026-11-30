 -  Fixed a small invalid request producing an error response many times its
    size. Each undefined field in a document added its own error, so a
    request of about 15 kilobytes repeating one unknown field returned about
    7,500 errors, and nesting the repetition deep in a recursive type made
    validating one such request use close to 100 megabytes of memory. The new
    `ExecutionOptions::request_error_limit`, with a default of 100, bounds the
    errors collected and returned for a document that fails parsing or
    validation; once it is reached, further errors are discarded and the last
    error is `too many errors; additional errors were omitted`. An error for
    an exceeded token, recursion, or validation-work limit is kept in place of
    other errors. Status codes are unchanged. Clients that relied on receiving
    every error of a document with more than 100 now receive only 99 of them
    until the application raises the limit. Existing exhaustive
    `ExecutionOptions` struct literals must add this field or use
    `..Default::default()`. [GHSA-2q5f-w9jv-ghvg]

[GHSA-2q5f-w9jv-ghvg]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-2q5f-w9jv-ghvg
