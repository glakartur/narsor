//! Tests for the built-in workflow and the search path that reaches it.

use std::fs;
use std::path::{Path, PathBuf};

use narsor_engine::domain::{ActionConfig, DecisionMaker};
use narsor_engine::workflow::{load_from_str, validate_source};
use narsor_engine::workflows::{
    builtin, builtin_names, ResolveError, WorkflowOrigin, WorkflowResolver, BUILTIN_WORKFLOWS,
};

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-workflows-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir_all(&path).expect("create directory under temp root");
        path
    }

    fn root(&self) -> PathBuf {
        self.dir("root")
    }

    fn root_workflows(&self) -> PathBuf {
        self.dir("root/workflows")
    }

    fn user_workflows(&self) -> PathBuf {
        self.dir("config/narsor/workflows")
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolver(root: &TempRoot) -> WorkflowResolver {
    WorkflowResolver::with_user_dir(root.root(), Some(root.user_workflows()))
}

fn write_workflow(directory: &Path, name: &str, body: &str) -> PathBuf {
    fs::create_dir_all(directory).expect("create workflow directory");
    let path = directory.join(name);
    fs::write(&path, body).expect("write workflow");
    path
}

fn marked_definition(marker: &str) -> String {
    format!(
        "name: {marker}\n\
         version: 1\n\
         description: A stand-in definition named {marker}.\n\
         states:\n\
         \x20 done:\n\
         \x20   description: Nothing to do.\n\
         terminal_states:\n\
         \x20 - done\n"
    )
}

#[test]
fn the_template_is_the_only_builtin_and_demonstrates_engine_features_safely() {
    assert_eq!(builtin_names(), vec!["template"]);
    assert_eq!(BUILTIN_WORKFLOWS.len(), 1);
    let entry = builtin("template").expect("template is built in");
    let violations = validate_source(entry.source).expect("template parses");
    assert!(violations.is_empty(), "{violations:?}");

    let definition = load_from_str(entry.source).expect("template loads");
    assert_eq!(definition.name, "template");
    assert_eq!(definition.inputs.len(), 1);
    assert_eq!(definition.globals.timeout_secs, Some(120));
    assert_eq!(
        definition
            .globals
            .retry_policy
            .as_ref()
            .map(|policy| policy.max_attempts),
        Some(2)
    );

    let demonstrate = &definition.states["demonstrate"];
    assert!(matches!(demonstrate.action, Some(ActionConfig::Script(_))));
    assert_eq!(demonstrate.variables[0].name, "example_value");
    assert_eq!(demonstrate.artifacts[0].name, "example_file");
    assert_eq!(
        demonstrate.choices[0].requires_variables,
        vec!["example_value"]
    );
    assert_eq!(
        demonstrate.choices[0].requires_artifacts,
        vec!["example_file"]
    );

    assert!(demonstrate.has_exit());

    let review = &definition.states["review"];
    assert!(matches!(review.action, Some(ActionConfig::Decision(_))));
    assert!(review.choices.iter().any(|choice| choice.label == "finish"));

    assert!(
        definition
            .states
            .values()
            .all(|state| !matches!(state.action, Some(ActionConfig::Agent(_)))),
        "the template does not invoke an agent"
    );

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows/template.yaml");
    assert_eq!(
        entry.source,
        fs::read_to_string(&path).expect("read template source"),
        "the embedded definition matches {}",
        path.display()
    );
}

/// The example workflows next to the template are not built in, but they are
/// part of the repository and must keep loading as the schema changes.
#[test]
fn every_example_workflow_in_the_repository_loads_and_validates() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows");
    let mut checked = Vec::new();
    for entry in fs::read_dir(&directory).expect("read workflows directory") {
        let path = entry.expect("read directory entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("yaml") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read workflow");
        load_from_str(&source).unwrap_or_else(|error| panic!("{} loads: {error}", path.display()));
        let violations = validate_source(&source)
            .unwrap_or_else(|error| panic!("{} parses: {error}", path.display()));
        assert!(
            violations.is_empty(),
            "{} validates: {violations:?}",
            path.display()
        );
        checked.push(path.file_name().unwrap().to_string_lossy().into_owned());
    }
    checked.sort();
    assert!(
        checked.contains(&"compound-engineering-change.yaml".to_string()),
        "the compound engineering example is checked: {checked:?}"
    );
}

/// The review gates of the compound engineering example put their wait
/// episodes on the queue `mr-review`, with the params the example catalogue's
/// review automations read. The label is the queue's business, not a param.
#[test]
fn the_review_gates_of_the_compound_engineering_example_watch_one_queue() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows/compound-engineering-change.yaml");
    let definition = load_from_str(&fs::read_to_string(&path).expect("read the example"))
        .expect("the example loads");

    for (gate, choice) in [
        ("requirements_questions", "answered"),
        ("plan_questions", "answered"),
        ("review_code", "feedback"),
    ] {
        let state = &definition.states[gate];
        let Some(ActionConfig::Decision(decision)) = &state.action else {
            panic!("{gate} is a decision");
        };
        assert_eq!(decision.by, DecisionMaker::Human, "{gate}");
        let watch = decision
            .watch
            .as_ref()
            .unwrap_or_else(|| panic!("{gate} watches"));
        assert_eq!(watch.queue, "mr-review", "{gate}");
        assert_eq!(
            watch.params.get("mr_url").map(String::as_str),
            Some("{{ context.workspace.code.pr_url }}"),
            "{gate}"
        );
        assert!(!watch.params.contains_key("label"), "{gate}");
        assert_eq!(watch.params.get("choice").map(String::as_str), Some(choice));
        assert!(
            state.choices.iter().any(|known| known.label == choice),
            "{gate} has the choice {choice}"
        );
    }
    let finalize_blocked = &definition.states["finalize_blocked"];
    assert!(
        matches!(&finalize_blocked.action, Some(ActionConfig::Decision(decision)) if decision.watch.is_none()),
        "finalize_blocked is not a review gate"
    );
}

#[test]
fn a_bare_name_and_a_suffixed_name_resolve_to_the_same_builtin() {
    let root = TempRoot::new();
    let resolver = resolver(&root);

    let bare = resolver
        .resolve_name("template")
        .expect("bare name resolves");
    assert_eq!(bare.origin, WorkflowOrigin::BuiltIn);
    assert_eq!(bare.name, "template");
    assert_eq!(
        bare.source,
        builtin("template").expect("built-in exists").source
    );
    assert!(bare.path().is_none());

    for suffixed in ["template.yaml", "template.yml"] {
        assert_eq!(
            resolver
                .resolve_name(suffixed)
                .expect("suffixed name resolves"),
            bare
        );
    }
}

#[test]
fn a_file_path_outside_the_catalogue_is_never_opened() {
    // The reference comes from a client: an absolute or a relative path to a
    // file outside the search directories must not reach it.
    let root = TempRoot::new();
    let outside = write_workflow(
        &root.dir("drafts"),
        "template.yaml",
        &marked_definition("from-the-file"),
    );
    let resolver = resolver(&root);

    for reference in [
        outside.display().to_string(),
        "../drafts/template.yaml".to_string(),
    ] {
        let resolved = resolver.resolve_name(&reference);
        assert!(
            matches!(resolved, Err(ResolveError::NotFound { .. })),
            "{reference}: {resolved:?}"
        );
    }
}

#[test]
fn the_root_directory_shadows_the_builtin() {
    let root = TempRoot::new();
    write_workflow(
        &root.root_workflows(),
        "template.yaml",
        &marked_definition("from-the-root"),
    );

    let resolved = resolver(&root)
        .resolve_name("template")
        .expect("template resolves");

    assert_eq!(resolved.origin.label(), "root");
    assert!(resolved.source.contains("from-the-root"));
}

#[test]
fn the_user_directory_shadows_the_builtin_but_loses_to_the_root() {
    let root = TempRoot::new();
    write_workflow(
        &root.user_workflows(),
        "template.yaml",
        &marked_definition("from-the-user-directory"),
    );

    let resolved = resolver(&root)
        .resolve_name("template")
        .expect("template resolves");
    assert_eq!(resolved.origin.label(), "user");
    assert!(resolved.source.contains("from-the-user-directory"));

    write_workflow(
        &root.root_workflows(),
        "template.yaml",
        &marked_definition("from-the-root"),
    );

    let resolved = resolver(&root)
        .resolve_name("template")
        .expect("template still resolves");
    assert_eq!(resolved.origin.label(), "root");
    assert!(resolved.source.contains("from-the-root"));
}

#[test]
fn an_unknown_name_lists_the_available_builtin() {
    let root = TempRoot::new();
    let error = resolver(&root)
        .resolve_name("no-such-workflow")
        .expect_err("unknown workflow does not resolve");
    let message = error.to_string();

    assert!(message.contains("no-such-workflow"));
    assert!(message.contains(&root.root_workflows().display().to_string()));
    assert!(message.contains(&root.user_workflows().display().to_string()));
    assert!(message.contains("template"));
}

#[test]
fn the_listing_reports_a_root_override_in_the_builtin_row() {
    let root = TempRoot::new();
    let resolver = resolver(&root);

    let entries = resolver.list();
    assert_eq!(entries.len(), 1, "only the template is built in");
    assert_eq!(entries[0].name, "template");
    assert_eq!(entries[0].origin, WorkflowOrigin::BuiltIn);
    assert!(!entries[0].is_override());
    assert!(entries[0].description.is_some());

    write_workflow(
        &root.root_workflows(),
        "template.yaml",
        &marked_definition("from-the-root"),
    );

    let entries = resolver.list();
    assert_eq!(entries.len(), 1, "the override is not a second row");
    assert_eq!(entries[0].name, "template");
    assert_eq!(entries[0].origin.label(), "root");
    assert!(entries[0].is_override());
    assert_eq!(entries[0].shadow_labels(), "built-in");
}
