 -  Added `Stored<T>`, `FieldMarker`, `Selection`, `Clone` on `ResolverError`,
    and child-selection dispatch methods so non-root Object leaf fields can
    resolve from parent struct fields and composite-result resolvers can
    inspect immediate child selections.  [[#156]]
