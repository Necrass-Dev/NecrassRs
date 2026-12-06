 -  Fixed validation of a subscription operation that selects no root field,
    such as `subscription { }` or a subscription whose only selection is an
    empty fragment. GraphQL September 2026 requires exactly one root field;
    validation now reports that the subscription must select exactly one root
    field, unless building the document already reported an error. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
