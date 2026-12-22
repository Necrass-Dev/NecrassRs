 -  Added a `description: Option<Node<str>>` field to
    `ast::VariableDefinition` (re-exported as
    `executable::VariableDefinition`), populated it during CST conversion,
    and updated the AST printer to emit variable descriptions following the
    block-string and control-character escaping rules.  This is a breaking
    change for code outside the crate that constructs `VariableDefinition`
    with a struct expression or destructures it exhaustively; add
    `description: None` (or `..` in patterns) when upgrading.  [[#124]]
