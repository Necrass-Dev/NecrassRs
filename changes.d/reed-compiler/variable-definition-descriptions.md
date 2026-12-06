 -  Fixed documents that place a comma after an alias name, a `...` spread,
    a definition description, or `extend`, or that describe a variable
    definition, failing to parse. A variable description is accepted but
    not kept: `ast::VariableDefinition` has no field for it yet, so printing
    the document drops it. [[#106], [#124]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
[#124]: https://github.com/Necrass-Dev/NecrassRs/issues/124
