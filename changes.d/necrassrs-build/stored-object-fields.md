 -  Changed code generation and resolver synchronization to resolve
    argument-free scalar and enum fields on non-root Objects from synchronized
    parent struct fields (supporting opt-in `necrassrs::Stored<T>`), expose
    `Args::selection()` on composite-result fields, and emit concrete
    non-generic Interface and Union output enums. When upgrading from 0.4,
    remove application-owned pass-through resolvers named by synchronization,
    populate the generated `crate::resolvers::<Object>` struct fields (moving
    any struct placed in a submodule behind an explicit `pub use`), drop
    generic type arguments from generated Interface and Union output types,
    and add `..` if destructuring composite-result `Args`.  [[#156]]
