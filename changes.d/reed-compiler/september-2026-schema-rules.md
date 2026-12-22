 -  Changed schema validation to reject a field marked `@deprecated` that
    implements an interface field that is not deprecated, as GraphQL
    September 2026 requires.  A schema with `interface I { f: Int }` and
    `type T implements I { f: Int @deprecated }` used to build and now fails.
    Deprecate the interface field as well, or remove `@deprecated` from the
    implementing field.  This is a breaking change.  [[#107]]
 -  Changed schema validation to reject `@oneOf` applied by an input object
    extension, such as `extend input A @oneOf { y: Int }`, which used to make
    `A` a OneOf input object.  Move `@oneOf` to the input object definition;
    an extension may still add fields to it.  This is a breaking change.
    [[#107]]
 -  Changed schema validation to reject `@specifiedBy` on a built-in scalar,
    such as `extend scalar Int @specifiedBy(url: "…")`, which used to expose
    the URL as `specifiedByURL`.  Remove the directive.  Directives that an
    extension applies to a built-in scalar are now validated like those on
    other scalars, so an undefined directive or one that does not allow the
    `SCALAR` location is rejected.  This is a breaking change.  [[#107]]
