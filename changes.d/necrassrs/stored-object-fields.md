 -  Added `Stored<T>`, `FieldMarker`, `Selection`, `Clone` on `ResolverError`,
    and child-selection dispatch methods so non-root Object leaf fields can
    resolve from parent struct fields and composite-result resolvers can
    inspect immediate child selections. `Field` now requires `FieldMarker`
    with `PARENT_TYPE` and `NAME` constants; custom `Field` implementations
    must implement `FieldMarker`.  [[#156]]
