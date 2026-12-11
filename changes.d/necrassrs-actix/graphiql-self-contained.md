 -  Fixed the built-in GraphiQL page running JavaScript fetched from esm.sh
    without integrity checks. A changed CDN response, or a new release of an
    editor dependency the page loaded without a pinned version, ran in the
    application's origin with the visitor's authority.
    `necrassrs_actix::graphiql_html()` now returns a self-contained page with
    GraphiQL, its editor workers, styles, and fonts inlined, and a Content
    Security Policy that allows only that inlined script to run. The page no
    longer needs network access beyond the GraphQL endpoint. It is about 7 MB
    before compression, and a Content Security Policy the application adds to
    the UI route must allow inline styles, `blob:` workers, and `data:` fonts.
    [GHSA-8qwx-wx77-2j85]

[GHSA-8qwx-wx77-2j85]: https://github.com/Necrass-Dev/NecrassRs/security/advisories/GHSA-8qwx-wx77-2j85
