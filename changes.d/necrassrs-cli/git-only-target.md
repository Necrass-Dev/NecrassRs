 -  `necrass init` now accepts a target directory whose only entry is `.git`,
    so a project can be created right after `git init` or in a freshly cloned
    empty repository. A `.git` symbolic link and any other existing entry are
    still rejected, and the error names the conflicting entry. [[#151]]
