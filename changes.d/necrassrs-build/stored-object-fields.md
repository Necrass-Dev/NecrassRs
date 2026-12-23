 -  Changed code generation and resolver synchronization to resolve
    argument-free scalar and enum fields on non-root Objects from synchronized
    parent struct fields (supporting opt-in `necrassrs::Stored<T>`), expose
    `Args::selection()` on composite-result fields, and emit concrete
    non-generic Interface and Union output enums.  [[#156]]
