---
priority: -10
---
 -  Fixed responses for an execution error under `__schema`. The error now
    propagates through the non-null `__schema` field and makes the response
    `data` null, as GraphQL September 2026 requires; the `__schema` key used
    to be dropped while the sibling fields were returned. The other root
    fields are no longer resolved in that case. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
