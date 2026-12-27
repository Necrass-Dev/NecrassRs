//! SDL validation, Rust generation, and resolver synchronization for Cargo builds.
//!
//! Add this crate to your application's build dependencies and call [`build`]
//! from `build.rs`. No installed CLI or separate generation command is required.
//!
//! # Build script
//!
//! ```no_run
//! fn main() -> Result<(), necrassrs_build::BuildError> {
//!     necrassrs_build::build("schema")
//! }
//! ```
//!
//! Include the disposable output in your application's `src/generated.rs`:
//!
//! ```text
//! include!(concat!(env!("OUT_DIR"), "/necrassrs.rs"));
//! ```
//!
//! Declare `mod generated;` and `mod resolvers;` in the application root.
//! Generated code refers to the application's `necrassrs` runtime dependency.
//! Contracts live in `generated::resolvers`, argument structs in
//! `generated::types::<Object>::<field>::Args`, and execution wiring in
//! `generated::dispatch`. The generated `SDL` constant contains the schema.
//!
//! # Source ownership
//!
//! **Building modifies `src/resolvers.rs`.** SDL owns resolver declarations;
//! applications own retained resolver bodies and unrelated code. New fields get
//! explicit `unimplemented!()` stubs. A rename is a deletion plus a new stub,
//! without body migration. When a field is deleted or renamed, its resolver is
//! removed only if it is an untouched generated stub; an edited body, attribute,
//! or comment stops synchronization before any resolver file is written, so the
//! application can remove or migrate it. Review source changes after editing
//! SDL. Retained bodies may need manual changes when arguments or result types
//! change.
//!
//! Generated query, mutation, and subscription contracts cover built-in and
//! custom scalars, enums, ordinary and OneOf input objects, lists, nullable
//! wrappers, recursive input boxing, owned Object results, recursive Object
//! relationships, and Interface and Union results. Custom scalar declarations
//! are synchronized in `src/resolvers/scalars.rs`. Borrowed Object results are
//! unsupported.
//! Applications must configure `panic = "abort"` in their root dev
//! and release profiles to enforce process termination on unimplemented calls.
//! This affects all panics; ordinary application failures should be returned as
//! runtime resolver errors.

use reed_compiler::Schema;
use std::path::{Path, PathBuf};

pub mod codegen;
mod directives;
mod relay;
mod sync;

pub use directives::DirectiveConfig;
pub use relay::RelayConfig;

/// Generates `OUT_DIR/necrassrs.rs` from `.graphql` files recursively discovered
/// under `schema_dir`, sorted by path. Symbolic-link entries are skipped.
/// Creates and synchronizes editable query, mutation, subscription, and Object
/// resolvers in `src/resolvers.rs` and the modules reachable from it.
///
/// Relative schema paths are resolved against the process's working directory
/// (the package root for a Cargo build script). Cargo supplies `OUT_DIR` and
/// `CARGO_MANIFEST_DIR`; the resolver file is under the latter. Emits Cargo
/// rebuild directives for the schema directory and discovered files. Paths
/// containing a line feed or carriage return are rejected before any directive
/// is emitted, because Cargo reads build script output one line at a time.
///
/// Retained fields keep their resolver bodies. Deleted and renamed fields lose
/// their old resolvers only when those are untouched generated stubs. Source is
/// written only when synchronization changes it.
///
/// # Errors
///
/// Returns [`BuildError`] for missing Cargo environment variables, filesystem
/// failures, paths that cannot be written into a Cargo directive, invalid SDL,
/// unsupported generation features, or invalid resolver source. Invalid SDL and
/// generation errors leave resolver source untouched.
/// Resolver synchronization rejects symbolic-link destinations and unparseable
/// source. Generated output is written before resolver synchronization, so an
/// error does not imply that no files changed. Writes are not atomic, and an
/// interrupted write may leave partial output.
///
/// See the [crate documentation](crate) for build-script setup.
pub fn build(schema_dir: impl AsRef<Path>) -> Result<(), BuildError> {
    Builder::new(schema_dir).build()
}

/// Configures SDL code generation and resolver synchronization for Cargo builds.
#[derive(Debug, Clone)]
pub struct Builder {
    schema_dir: PathBuf,
    directives: DirectiveConfig,
    relay: RelayConfig,
}

impl Builder {
    /// Creates a builder targeting `.graphql` files under `schema_dir`.
    pub fn new(schema_dir: impl AsRef<Path>) -> Self {
        Self {
            schema_dir: schema_dir.as_ref().to_path_buf(),
            directives: DirectiveConfig::default(),
            relay: RelayConfig::default(),
        }
    }

    /// Marks a custom directive as annotation-only (kept in SDL, no runtime implementation).
    pub fn annotation_directive(mut self, name: impl Into<String>) -> Self {
        self.directives.annotation_directives.insert(name.into());
        self
    }

    /// Marks multiple custom directives as annotation-only.
    pub fn annotation_directives<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.directives
            .annotation_directives
            .extend(names.into_iter().map(Into::into));
        self
    }

    /// Marks a custom directive as codegen-only (stripped from `generated::SDL`, no runtime implementation).
    pub fn codegen_directive(mut self, name: impl Into<String>) -> Self {
        self.directives.codegen_directives.insert(name.into());
        self
    }

    /// Marks multiple custom directives as codegen-only.
    pub fn codegen_directives<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.directives
            .codegen_directives
            .extend(names.into_iter().map(Into::into));
        self
    }

    /// Opts a conforming GraphQL `*Connection` Object type into mapping to `necrassrs::relay::Connection<Node>`.
    pub fn relay_connection(mut self, name: impl Into<String>) -> Self {
        self.relay.connections.insert(name.into());
        self
    }

    /// Opts multiple conforming GraphQL `*Connection` Object types into Relay result mapping.
    pub fn relay_connections<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.relay
            .connections
            .extend(names.into_iter().map(Into::into));
        self
    }

    /// Runs validation, code generation, and resolver/directive synchronization.
    pub fn build(self) -> Result<(), BuildError> {
        self.directives
            .validate()
            .map_err(BuildError::Configuration)?;
        self.relay.validate().map_err(BuildError::Configuration)?;
        let out_dir = std::env::var("OUT_DIR").map_err(|source| BuildError::Environment {
            variable: "OUT_DIR",
            source,
        })?;
        let manifest_dir =
            std::env::var("CARGO_MANIFEST_DIR").map_err(|source| BuildError::Environment {
                variable: "CARGO_MANIFEST_DIR",
                source,
            })?;
        build_at_with_config(
            &self.schema_dir,
            Path::new(&out_dir),
            Path::new(&manifest_dir),
            &self.directives,
            &self.relay,
        )
    }
}

#[allow(dead_code)]
fn build_at(schema_dir: &Path, out_dir: &Path, manifest_dir: &Path) -> Result<(), BuildError> {
    build_at_with_config(
        schema_dir,
        out_dir,
        manifest_dir,
        &DirectiveConfig::default(),
        &RelayConfig::default(),
    )
}

fn build_at_with_config(
    schema_dir: &Path,
    out_dir: &Path,
    manifest_dir: &Path,
    directives: &DirectiveConfig,
    relay: &RelayConfig,
) -> Result<(), BuildError> {
    directives.validate().map_err(BuildError::Configuration)?;
    relay.validate().map_err(BuildError::Configuration)?;
    let mut paths = schema_paths(schema_dir)?;

    // Keep generated output deterministic for the same inputs.
    paths.sort();
    rerun_if_changed(std::iter::once(schema_dir).chain(paths.iter().map(PathBuf::as_path)))?;

    let builder = paths
        .into_iter()
        .try_fold(Schema::builder(), |builder, path| {
            let source = std::fs::read_to_string(&path).map_err(|source| BuildError::Io {
                path: path.clone(),
                source,
            })?;

            Ok::<_, BuildError>(builder.parse(source, path))
        })?;

    let schema = builder
        .build()
        .map_err(|error| BuildError::Schema(error.errors))?
        .validate()
        .map_err(|error| BuildError::Schema(error.errors))?;
    let generated =
        codegen::generate_with_relay(&schema, directives, relay).map_err(BuildError::Codegen)?;
    let output = out_dir.join("necrassrs.rs");
    std::fs::write(&output, generated).map_err(|source| BuildError::Io {
        path: output,
        source,
    })?;

    let resolver_path = manifest_dir.join("src/resolvers.rs");

    sync::synchronize_with_relay(&schema, &resolver_path, directives, relay)
}

fn schema_paths(directory: &Path) -> Result<Vec<PathBuf>, BuildError> {
    std::fs::read_dir(directory)
        .map_err(|source| BuildError::Io {
            path: directory.to_path_buf(),
            source,
        })?
        .try_fold(Vec::new(), |mut paths, entry| {
            let entry = entry.map_err(|source| BuildError::Io {
                path: directory.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            // Inspect the entry itself so symbolic links are not followed.
            let file_type = entry.file_type().map_err(|source| BuildError::Io {
                path: path.clone(),
                source,
            })?;

            if file_type.is_dir() {
                paths.extend(schema_paths(&path)?);
            } else if file_type.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "graphql")
            {
                paths.push(path);
            }

            Ok(paths)
        })
}

/// Rejects paths that would end a line of Cargo build script output early.
///
/// Cargo splits build script stdout into lines and reads each `cargo::` line as
/// an instruction, so a line break inside a printed path would let the rest of
/// the path become a separate instruction.
pub(crate) fn check_directive_paths<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
) -> Result<(), BuildError> {
    match paths.into_iter().find(|path| {
        path.as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|byte| matches!(byte, b'\n' | b'\r'))
    }) {
        Some(path) => Err(BuildError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path contains a line break, which Cargo build script directives cannot represent",
            ),
        }),
        None => Ok(()),
    }
}

/// Emits `cargo::rerun-if-changed` for every path, or nothing if any path is
/// rejected by [`check_directive_paths`].
pub(crate) fn rerun_if_changed<'a>(
    paths: impl IntoIterator<Item = &'a Path> + Clone,
) -> Result<(), BuildError> {
    check_directive_paths(paths.clone())?;
    for path in paths {
        println!("cargo::rerun-if-changed={}", path.display());
    }
    Ok(())
}

/// Displays a path with line breaks escaped so that error reports stay on one
/// line, including when a build script forwards them as `cargo::error=`.
struct EscapedPath<'a>(&'a Path);

impl std::fmt::Display for EscapedPath<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write;

        for character in self.0.to_string_lossy().chars() {
            match character {
                '\n' => formatter.write_str("\\n")?,
                '\r' => formatter.write_str("\\r")?,
                character => formatter.write_char(character)?,
            }
        }
        Ok(())
    }
}

/// A failure while reading inputs, generating contracts, or synchronizing source.
#[derive(Debug)]
pub enum BuildError {
    /// A required Cargo environment variable is missing or is not Unicode.
    Environment {
        /// Name of the required variable.
        variable: &'static str,
        /// Environment lookup failure.
        source: std::env::VarError,
    },
    /// A filesystem operation failed, including a rejected source destination.
    Io {
        /// Path associated with the failure.
        path: std::path::PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// SDL parsing or schema validation diagnostics from Reed Compiler.
    Schema(reed_compiler::validation::DiagnosticList),
    /// A valid GraphQL schema uses an unsupported generation feature.
    Codegen(codegen::CodegenError),
    /// Invalid build configuration.
    Configuration(String),
    /// Existing or synchronized resolver source could not be parsed or reconciled.
    ResolverSource {
        /// Resolver implementation file.
        path: PathBuf,
        /// Source parsing or reconciliation error.
        source: syn::Error,
    },
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Environment { variable, source } => {
                write!(
                    formatter,
                    "Could not read environment variable {variable}: {source}"
                )
            }
            Self::Io { path, source } => write!(formatter, "{}: {source}", EscapedPath(path)),
            Self::Schema(diagnostics) => std::fmt::Display::fmt(diagnostics, formatter),
            Self::Codegen(error) => std::fmt::Display::fmt(error, formatter),
            Self::Configuration(message) => formatter.write_str(message),
            Self::ResolverSource { path, source } => {
                write!(formatter, "{}: {source}", EscapedPath(path))
            }
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Environment { source, .. } => Some(source),
            Self::Io { source, .. } => Some(source),
            Self::Schema(_) => None,
            Self::Codegen(error) => Some(error),
            Self::Configuration(_) => None,
            Self::ResolverSource { source, .. } => Some(source),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct BuildDir(PathBuf);

    #[test]
    fn builder_bulk_directive_setters_and_configuration_error_work() {
        let builder = Builder::new("schema")
            .annotation_directives(["tag", "doc"])
            .codegen_directives(["batch", "internal"]);
        assert!(builder.directives.annotation_directives.contains("tag"));
        assert!(builder.directives.annotation_directives.contains("doc"));
        assert!(builder.directives.codegen_directives.contains("batch"));
        assert!(builder.directives.codegen_directives.contains("internal"));
        assert!(builder.directives.validate().is_ok());

        let err = BuildError::Configuration("invalid directive".into());
        assert!(err.to_string().contains("invalid directive"));
        assert!(std::error::Error::source(&err).is_none());
    }

    impl BuildDir {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "necrassrs-build-unit-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn build(&self) -> Result<(), BuildError> {
            super::build_at(&self.0.join("schema"), &self.0.join("out"), &self.0)
        }
    }

    impl Drop for BuildDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn discovers_nested_graphql_files_without_following_symlinks() {
        let directory = BuildDir::new();
        let schema = directory.0.join("schema");
        std::fs::create_dir_all(schema.join("nested")).unwrap();
        std::fs::write(schema.join("b.graphql"), "type Query { b: String! }").unwrap();
        std::fs::write(
            schema.join("nested/a.graphql"),
            "extend type Query { a: String! }",
        )
        .unwrap();
        std::fs::write(schema.join("ignore.txt"), "ignored").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(schema.join("b.graphql"), schema.join("link.graphql"))
                .unwrap();
            std::os::unix::fs::symlink(schema.join("nested"), schema.join("linked_dir")).unwrap();
        }

        let mut paths = schema_paths(&schema).unwrap();
        paths.sort();
        assert_eq!(
            paths,
            [schema.join("b.graphql"), schema.join("nested/a.graphql")]
        );
        assert!(matches!(
            schema_paths(&schema.join("missing")),
            Err(BuildError::Io { .. })
        ));
    }

    #[test]
    fn build_generates_contract_and_editable_resolvers() {
        let directory = BuildDir::new();
        std::fs::create_dir_all(directory.0.join("schema/nested")).unwrap();
        std::fs::create_dir(directory.0.join("out")).unwrap();
        std::fs::create_dir(directory.0.join("src")).unwrap();
        std::fs::write(
            directory.0.join("schema/query.graphql"),
            "type Query { hello: String! }",
        )
        .unwrap();
        std::fs::write(
            directory.0.join("schema/nested/extra.graphql"),
            "extend type Query { extra: String! }",
        )
        .unwrap();

        directory.build().unwrap();
        let generated = std::fs::read_to_string(directory.0.join("out/necrassrs.rs")).unwrap();
        let resolvers = std::fs::read_to_string(directory.0.join("src/resolvers.rs")).unwrap();
        assert!(generated.contains("hello"));
        assert!(generated.contains("extra"));
        assert!(resolvers.contains("fields::Query::hello"));
        assert!(resolvers.contains("fields::Query::extra"));

        directory.build().unwrap();
        assert_eq!(
            std::fs::read_to_string(directory.0.join("src/resolvers.rs")).unwrap(),
            resolvers
        );
    }

    #[test]
    fn validation_errors_leave_existing_source_untouched() {
        let directory = BuildDir::new();
        std::fs::create_dir(directory.0.join("schema")).unwrap();
        std::fs::create_dir(directory.0.join("out")).unwrap();
        std::fs::create_dir(directory.0.join("src")).unwrap();
        let sdl = directory.0.join("schema/query.graphql");
        let resolver = directory.0.join("src/resolvers.rs");
        std::fs::write(&resolver, "user code").unwrap();
        std::fs::write(&sdl, "type Query { hello(: String!): String! }").unwrap();

        assert!(matches!(directory.build(), Err(BuildError::Schema(_))));
        assert_eq!(std::fs::read_to_string(&resolver).unwrap(), "user code");
    }

    #[test]
    fn reports_missing_inputs_and_output_destinations() {
        let directory = BuildDir::new();
        assert!(matches!(directory.build(), Err(BuildError::Io { .. })));

        std::fs::create_dir(directory.0.join("schema")).unwrap();
        std::fs::write(
            directory.0.join("schema/query.graphql"),
            "type Query { hello: String! }",
        )
        .unwrap();
        assert!(matches!(directory.build(), Err(BuildError::Io { .. })));

        std::fs::create_dir(directory.0.join("out")).unwrap();
        assert!(matches!(directory.build(), Err(BuildError::Io { .. })));
    }

    #[test]
    fn build_errors_expose_their_causes_and_locations() {
        use std::error::Error;

        let path = PathBuf::from("schema/query.graphql");
        let errors = [
            BuildError::Environment {
                variable: "OUT_DIR",
                source: std::env::VarError::NotPresent,
            },
            BuildError::Io {
                path: path.clone(),
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            },
            BuildError::ResolverSource {
                path,
                source: syn::Error::new(proc_macro2::Span::call_site(), "invalid resolver"),
            },
        ];
        for (error, expected) in
            errors
                .into_iter()
                .zip(["OUT_DIR", "schema/query.graphql", "invalid resolver"])
        {
            assert!(error.to_string().contains(expected));
            assert!(error.source().is_some());
        }

        let invalid = Schema::parse_and_validate(
            "type Query { hello(: String!): String! }",
            "schema.graphql",
        )
        .unwrap_err();
        let schema_error = BuildError::Schema(invalid.errors);
        assert!(!schema_error.to_string().is_empty());
        assert!(schema_error.source().is_none());

        let valid =
            Schema::parse_and_validate("type Query { query: Query }", "schema.graphql").unwrap();
        let codegen_error = BuildError::Codegen(codegen::generate(&valid).unwrap_err());
        assert!(
            codegen_error
                .to_string()
                .contains("Unsupported return type at Query.query")
        );
        assert!(codegen_error.source().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_schema_paths_that_would_split_cargo_directives() {
        for (directory_name, file_name) in [
            ("nested", "a\ncargo::rustc-cfg=injected\nz.graphql"),
            ("nested\ncargo::rustc-env=INJECTED=1\nx", "a.graphql"),
            ("nested", "a\rcargo::rustc-cfg=injected\rz.graphql"),
        ] {
            let directory = BuildDir::new();
            let nested = directory.0.join("schema").join(directory_name);
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::create_dir(directory.0.join("out")).unwrap();
            std::fs::create_dir(directory.0.join("src")).unwrap();
            std::fs::write(
                directory.0.join("schema/query.graphql"),
                "type Query { hello: String! }",
            )
            .unwrap();
            std::fs::write(
                nested.join(file_name),
                "extend type Query { extra: String! }",
            )
            .unwrap();

            let error = directory.build().unwrap_err();
            let BuildError::Io { path, source } = &error else {
                panic!("unexpected error: {error:?}");
            };
            assert_eq!(path, &nested.join(file_name));
            assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
            let message = error.to_string();
            assert!(!message.contains(['\n', '\r']), "{message:?}");
            assert!(!directory.0.join("out/necrassrs.rs").exists());
            assert!(!directory.0.join("src/resolvers.rs").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_resolver_watch_paths_before_writing_source() {
        let directory = BuildDir::new();
        let manifest = directory.0.join("app\ncargo::rustc-cfg=injected");
        std::fs::create_dir_all(directory.0.join("schema")).unwrap();
        std::fs::create_dir(directory.0.join("out")).unwrap();
        std::fs::create_dir_all(manifest.join("src")).unwrap();
        std::fs::write(
            directory.0.join("schema/query.graphql"),
            "type Query { hello: String! }",
        )
        .unwrap();

        let error = super::build_at(
            &directory.0.join("schema"),
            &directory.0.join("out"),
            &manifest,
        )
        .unwrap_err();
        assert!(
            matches!(
                &error,
                BuildError::Io { path, source }
                    if path == &manifest.join("src/resolvers.rs")
                        && source.kind() == std::io::ErrorKind::InvalidInput
            ),
            "{error:?}"
        );
        assert!(!manifest.join("src/resolvers.rs").exists());
    }
}
