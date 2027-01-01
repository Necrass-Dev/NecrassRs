import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";
import solid from "@astrojs/solid-js";
import mermaid from "astro-mermaid";

export default defineConfig({
  site: "https://necrass.rs",
  trailingSlash: "always",
  redirects: {
    "/docs/installation/": "/docs/quickstart/",
    "/docs/schema-first-workflow/": "/docs/how-it-works/",
    "/docs/integration/": "/docs/http-integration/",
    "/docs/types/": "/docs/type-mappings/",
  },
  integrations: [
    mermaid({ enableLog: false }),
    solid(),
    starlight({
      title: "NecrassRs",
      description: "Your schema leads. Rust delivers.",
      logo: { src: "../logo/necrassrs.svg" },
      social: [
        { icon: "github", label: "GitHub", href: "https://github.com/Necrass-Dev/NecrassRs" },
      ],
      customCss: ["./src/styles/docs.css"],
      sidebar: [
        {
          label: "Getting Started",
          items: [
            {
              label: "What is NecrassRs?",
              slug: "docs",
            },
            "docs/quickstart",
            "docs/how-it-works",
            "docs/tutorial",
          ],
        },
        {
          label: "Guides",
          items: [
            {
              label: "Resolver Basics",
              items: [
                "docs/objects-and-resolvers",
                "docs/arguments-and-inputs",
                "docs/context-and-errors",
                "docs/resolver-files",
              ],
            },
            {
              label: "Schema & Execution",
              items: [
                "docs/custom-scalars",
                "docs/directives",
                "docs/batch-loading",
                "docs/relay",
                "docs/subscriptions",
                "docs/testing",
              ],
            },
            {
              label: "Serving & Observability",
              items: ["docs/http-integration", "docs/graphiql", "docs/opentelemetry"],
            },
          ],
        },
        {
          label: "Example Projects",
          items: ["docs/personnel-management", "docs/subscription-console"],
        },
        {
          label: "Reference",
          items: [
            "docs/type-mappings",
            "docs/build-configuration",
            "docs/cli",
            "docs/graphql-over-http",
            "docs/tracing-spans",
            {
              label: "Rust API (docs.rs)",
              link: "https://docs.rs/necrassrs/",
              attrs: { target: "_blank", rel: "noopener" },
            },
          ],
        },
        {
          label: "Concepts",
          items: [
            "docs/execution-model",
            {
              label: "Reed",
              slug: "docs/reed",
            },
          ],
        },
        {
          label: "Contributing",
          collapsed: true,
          items: ["docs/contributing", "docs/writing-an-adapter"],
        },
      ],
    }),
  ],
});
