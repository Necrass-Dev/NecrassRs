 -  Changed how strings are printed. Quoted strings now escape U+007F to
    U+009F like U+0000 to U+001F, and a description that contains a control
    character other than a line feed or tab is printed as an escaped quoted
    string instead of a block string, which printed the character raw. GraphQL
    September 2026 recommends escape sequences for both ranges. [[#120]]

[#120]: https://github.com/Necrass-Dev/NecrassRs/issues/120
