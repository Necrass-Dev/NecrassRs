 -  Fixed a variable definition without a colon, such as `$a Int`, reporting
    `expected a Name` along with follow-on syntax errors. The request now
    fails with a single `expected COLON, got Int` error. [[#132]]

[#132]: https://github.com/Necrass-Dev/NecrassRs/issues/132
