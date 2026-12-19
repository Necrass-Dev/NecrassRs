use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn help_version_and_invalid_invocations_do_not_create_files() {
    let directory = TestDirectory::new();
    for args in [vec!["--help"], vec!["init", "--help"], vec!["--version"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_necrass"))
            .current_dir(&directory.0)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
    }
    for args in [
        vec![],
        vec!["init", "new-project", "--framework", "unknown"],
        vec!["init", "new-project", "--name", "bad name"],
        vec!["init", "--unknown"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_necrass"))
            .current_dir(&directory.0)
            .args(&args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        if args.is_empty() {
            assert!(stderr.contains("requires a terminal"), "{stderr}");
        }
        assert!(!output.stderr.is_empty());
    }
    assert!(fs::read_dir(&directory.0).unwrap().next().is_none());
}

#[test]
fn init_creates_project_at_explicit_path_and_name() {
    let directory = TestDirectory::new();
    let project = directory.0.join("my-api");
    let output = Command::new(env!("CARGO_BIN_EXE_necrass"))
        .arg("init")
        .arg(&project)
        .args(["--name", "custom-api"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        fs::read_to_string(project.join("Cargo.toml"))
            .unwrap()
            .contains("name = \"custom-api\""),
    );
    for path in [
        ".gitignore",
        "README.md",
        "build.rs",
        "schema/schema.graphql",
        "src/main.rs",
        "src/options.rs",
        "src/generated.rs",
        "src/resolvers.rs",
    ] {
        assert!(project.join(path).is_file(), "missing {path}");
    }
    let gitignore = fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(
        gitignore.lines().any(|line| line == "/target/"),
        "missing target ignore: {gitignore:?}"
    );
    assert!(
        !gitignore
            .lines()
            .any(|line| line.trim_end_matches('/') == "Cargo.lock"),
        "Cargo.lock must stay committable for repeatable builds: {gitignore:?}"
    );
    let main = fs::read_to_string(project.join("src/main.rs")).unwrap();
    assert!(main.contains("graphiql_html(\"/graphql\")"));
    assert!(main.contains(".route(\"/graphiql\", get("));
    assert!(main.contains("execute_with_options"));
    let options = fs::read_to_string(project.join("src/options.rs")).unwrap();
    assert!(options.contains("ExecutionOptions::default()"));
    for option in [
        ".introspection(",
        ".trace_scalars(",
        ".validation_work_multiplier(",
        ".token_limit(",
        ".request_error_limit(",
        ".introspection_list_depth_limit(",
        ".introspection_node_limit(",
        ".argument_work_limit(",
        ".field_limit(",
        ".list_item_limit(",
        ".variable_depth_limit(",
    ] {
        assert!(options.contains(option), "missing {option}");
    }
    assert!(!options.contains("..Default::default()"));

    let manifest = fs::read(project.join("Cargo.toml")).unwrap();
    let repeated = Command::new(env!("CARGO_BIN_EXE_necrass"))
        .arg("init")
        .arg(&project)
        .args(["--name", "custom-api"])
        .output()
        .unwrap();
    assert!(!repeated.status.success());
    assert_eq!(fs::read(project.join("Cargo.toml")).unwrap(), manifest);
}

#[test]
fn actix_init_uses_a_separate_graphiql_route() {
    let directory = TestDirectory::new();
    let project = directory.0.join("actix-api");
    let output = Command::new(env!("CARGO_BIN_EXE_necrass"))
        .arg("init")
        .arg(&project)
        .args(["--framework", "actix"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let main = fs::read_to_string(project.join("src/main.rs")).unwrap();
    assert!(main.contains("\"/graphiql\""));
    assert!(main.contains("graphiql_html(\"/graphql\")"));
    assert!(main.contains("execute_with_options"));
}

#[test]
fn init_accepts_a_target_that_contains_only_git_metadata() {
    let directory = TestDirectory::new();
    let repository = directory.0.join("repository");
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let worktree = directory.0.join("worktree");
    fs::create_dir(&worktree).unwrap();
    fs::write(worktree.join(".git"), "gitdir: ../repository/.git\n").unwrap();

    for project in [&repository, &worktree] {
        let output = init_in(project);
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        for path in ["Cargo.toml", ".gitignore", "src/main.rs"] {
            assert!(project.join(path).is_file(), "missing {path}");
        }
    }
    assert_eq!(entries(&repository.join(".git")), ["HEAD"]);
    assert_eq!(
        fs::read_to_string(repository.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert_eq!(
        fs::read_to_string(worktree.join(".git")).unwrap(),
        "gitdir: ../repository/.git\n"
    );
}

#[test]
fn init_rejects_git_metadata_beside_other_entries() {
    let directory = TestDirectory::new();
    let project = &directory.0;
    fs::create_dir(project.join(".git")).unwrap();
    fs::write(project.join("README.md"), "keep this").unwrap();

    let output = init_in(project);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "found `README.md`",
        "Only `.git` may already exist",
        "create the project in a new directory and move the generated files into this one",
    ] {
        assert!(stderr.contains(expected), "missing {expected:?}: {stderr}");
    }
    assert_eq!(entries(project), [".git", "README.md"]);
    assert!(entries(&project.join(".git")).is_empty());
    assert_eq!(
        fs::read_to_string(project.join("README.md")).unwrap(),
        "keep this"
    );
}

#[cfg(unix)]
#[test]
fn init_rejects_a_symbolic_link_named_git() {
    let directory = TestDirectory::new();
    let repository = directory.0.join("repository");
    fs::create_dir_all(repository.join(".git")).unwrap();
    let project = directory.0.join("project");
    fs::create_dir(&project).unwrap();
    std::os::unix::fs::symlink(repository.join(".git"), project.join(".git")).unwrap();

    let output = init_in(&project);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("`.git` is a symbolic link"), "{stderr}");
    assert_eq!(entries(&project), [".git"]);
    assert!(entries(&repository.join(".git")).is_empty());
}

fn init_in(project: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_necrass"))
        .current_dir(project)
        .args(["init", ".", "--name", "git-project"])
        .output()
        .unwrap()
}

fn entries(path: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn generated_consumer_builds_and_rebuilds_without_the_cli() {
    for framework in ["axum", "actix"] {
        check_generated_consumer(framework);
    }
}

fn check_generated_consumer(framework: &str) {
    let directory = TestDirectory::new();
    let project = directory.0.join("consumer");
    let init = Command::new(env!("CARGO_BIN_EXE_necrass"))
        .arg("init")
        .arg(&project)
        .args(["--framework", framework])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = project.join("Cargo.toml");
    let mut source = fs::read_to_string(&manifest).unwrap();
    let other_framework = if framework == "axum" { "actix" } else { "axum" };
    assert!(!source.contains(&format!("necrassrs-{other_framework}")));
    assert!(source.contains("panic = \"abort\""));
    assert!(!source.contains("rev ="));
    assert!(!source.contains("branch ="));
    assert!(!source.contains("tag ="));
    assert!(!source.contains("apollo-compiler"));
    let adapter = format!("necrassrs-{framework}");
    let version = env!("CARGO_PKG_VERSION");
    for package in ["necrassrs", adapter.as_str(), "necrassrs-build"] {
        let registry = format!("{package} = \"{version}\"");
        let path = workspace
            .join("crates")
            .join(package)
            .canonicalize()
            .unwrap();
        let local = format!("{package} = {{ path = {path:?}, version = \"{version}\" }}");
        assert!(
            source.contains(&registry),
            "missing registry dependency for {package}"
        );
        source = source.replace(&registry, &local);
    }
    fs::write(manifest, source).unwrap();
    fs::copy(workspace.join("Cargo.lock"), project.join("Cargo.lock")).unwrap();

    let build = || {
        Command::new(env!("CARGO"))
            .current_dir(&project)
            .env("CARGO_TERM_COLOR", "never")
            .env("NO_COLOR", "1")
            .args(["build", "--offline", "--target-dir"])
            .arg(workspace.join("target/cargo-consumer"))
            .output()
            .unwrap()
    };
    let first = build();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );

    fs::write(
        project.join("schema/schema.graphql"),
        "type Query { hello(name: String!): String! ping: String! }",
    )
    .unwrap();
    let build_script = project.join("build.rs");
    let mut script = fs::read_to_string(&build_script).unwrap();
    script.push('\n');
    fs::write(&build_script, &script).unwrap();
    let second = build();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let resolvers = fs::read_to_string(project.join("src/resolvers.rs")).unwrap();
    assert!(resolvers.contains("Hello, {}"));
    assert!(resolvers.contains("fields::Query::ping"), "{resolvers}");
    assert!(resolvers.contains("unimplemented!()"));

    fs::write(
        project.join("schema/schema.graphql"),
        "scalar Timestamp\ntype Query { hello(name: Timestamp!): String! }",
    )
    .unwrap();
    script.push('\n');
    fs::write(build_script, script).unwrap();
    let invalid = build();
    assert!(!invalid.status.success());
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(stderr.contains("Timestamp"), "{stderr}");
    assert!(stderr.contains("Display"), "{stderr}");
    assert!(
        !stderr.contains("\u{1b}["),
        "diagnostics must remain readable without color"
    );
}

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "necrassrs-cli-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
