---
priority: -10
---
 -  Fixed an empty subscription operation, such as `subscription { }`, passing
    validation. It is now a validation error (HTTP 422 in the adapters);
    single-response execution used to report it as a subscription that
    requires a response stream (406), and `subscribe` rejected it only after
    validation. [[#106]]

[#106]: https://github.com/Necrass-Dev/NecrassRs/issues/106
