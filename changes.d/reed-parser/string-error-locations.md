 -  Fixed lexer errors inside a string value reporting the start of the
    string instead of the offending characters. `unexpected line terminator`
    now points at the line terminator, and `unexpected escaped character` and
    `invalid unicode escape sequence` point at the escape sequence. When a
    string has several such problems, the first one is reported. `Error::data`
    still holds the whole string token, and the new `Error::range` method
    returns the reported byte range. [[#132]]

[#132]: https://github.com/Necrass-Dev/NecrassRs/issues/132
