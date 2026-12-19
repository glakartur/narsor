use std::fs;
use std::path::{Path, PathBuf};

use narsor_engine::domain::{ExecutionStatus, Workspace};
use narsor_engine::engine::{Engine, HumanInputDelivery};
use narsor_engine::persistence::ExecutionStore;
use narsor_engine::workflow::load_from_file;
use serde_json::{json, Map};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-template-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temporary root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn template_runs_a_no_op_script_then_waits_for_a_human_choice() {
    let root = TempRoot::new();
    let definition =
        load_from_file(Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows/template.yaml"))
            .expect("load the built-in template");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace");
    let engine = Engine::new(ExecutionStore::new(root.path().join("store")));

    let waiting = engine
        .start_and_run(
            &definition,
            json!({"example_text": "hello engine"}),
            Workspace::local_folder(workspace.to_string_lossy().into_owned()),
        )
        .await
        .expect("run the template");

    assert_eq!(waiting.status, ExecutionStatus::InputNeeded);
    assert_eq!(waiting.current_state.as_deref(), Some("review"));
    assert_eq!(
        waiting.context.variables.get("example_value"),
        Some(&json!("sample"))
    );
    assert_eq!(
        waiting
            .context
            .artifacts
            .get("example_file")
            .map(|artifact| artifact.location.as_str()),
        Some("template-example.txt")
    );
    assert!(!workspace.join("template-example.txt").exists());

    let completed = engine
        .deliver_human_input(
            &definition,
            &waiting.id,
            &HumanInputDelivery::with_values(Map::from_iter([(
                "comment".to_string(),
                json!("looks good"),
            )]))
            .choosing("finish"),
        )
        .await
        .expect("deliver the human choice");

    assert_eq!(completed.status, ExecutionStatus::Completed);
    assert_eq!(completed.current_state.as_deref(), Some("completed"));
    assert_eq!(
        completed.context.variables.get("outcome"),
        Some(&json!("finished"))
    );
    assert!(!workspace.join("template-example.txt").exists());
}

// ---------------------------------------------------------------------------
// Workflows of a shared catalog set (U4: R4, R6, AE1; KTD1, KTD12)
// ---------------------------------------------------------------------------

mod catalog_sets {
    use super::TempRoot;

    use std::fs;
    use std::path::Path;

    use narsor_engine::domain::{ActionConfig, RepositorySource};
    use narsor_engine::workflows::{ResolveError, WorkflowOrigin, WorkflowResolver};

    /// A workflow titled by its description, with one gate on `queue`.
    fn workflow(description: &str, queue: &str) -> String {
        format!(
            "schema: v2\nname: review\nversion: 1\ndescription: {description}\nstates:\n  \
             ask:\n    action:\n      type: decision\n      by: human\n      message: m\n      \
             watch:\n        queue: {queue}\n    choices:\n      go: {{ next: done }}\n  \
             done:\n    description: end\nterminal_states:\n  done: completed\n"
        )
    }

    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create directory");
        fs::write(path, contents).expect("write file");
    }

    fn resolver(root: &Path) -> WorkflowResolver {
        WorkflowResolver::with_user_dir(root, None)
    }

    /// The queue the `ask` gate of the loaded workflow `name` watches.
    fn sealed_queue(root: &Path, name: &str) -> String {
        let definition = resolver(root)
            .resolve_name(name)
            .expect("resolves")
            .load()
            .expect("loads");
        match &definition.states["ask"].action {
            Some(ActionConfig::Decision(decision)) => {
                decision.watch.as_ref().expect("a watch").queue.clone()
            }
            other => panic!("a decision expected, got {other:?}"),
        }
    }

    #[test]
    fn a_qualified_name_reaches_the_set_and_a_plain_name_the_local_copy() {
        let root = TempRoot::new();
        write(
            root.path(),
            "workflows/review.yaml",
            &workflow("Local", "q"),
        );
        write(
            root.path(),
            "sets/team/workflows/review.yaml",
            &workflow("Team", "q"),
        );
        let resolver = resolver(root.path());

        let set = resolver.resolve_name("team/review").expect("set workflow");
        let local = resolver.resolve_name("review").expect("local workflow");

        assert!(set.source.contains("description: Team"), "{}", set.source);
        assert_eq!(set.origin.set_prefix(), Some("team"));
        assert!(
            local.source.contains("description: Local"),
            "{}",
            local.source
        );
        assert!(matches!(local.origin, WorkflowOrigin::Root(_)));

        let listed: Vec<(String, Option<String>)> = resolver
            .list()
            .into_iter()
            .map(|entry| (entry.name, entry.origin.set_prefix().map(str::to_string)))
            .collect();
        assert!(listed.contains(&("review".to_string(), None)), "{listed:?}");
        assert!(
            listed.contains(&("team/review".to_string(), Some("team".to_string()))),
            "{listed:?}"
        );
    }

    #[test]
    fn a_qualified_name_never_falls_back_or_leaves_the_set() {
        let root = TempRoot::new();
        write(
            root.path(),
            "workflows/review.yaml",
            &workflow("Local", "q"),
        );
        write(root.path(), "workflows/x.yaml", &workflow("Escape", "q"));
        write(
            root.path(),
            "sets/team/workflows/review.yaml",
            &workflow("Team", "q"),
        );
        let resolver = resolver(root.path());

        for reference in [
            "team/missing",
            "nope/review",
            "team/../x",
            "team/..",
            "../workflows/x",
        ] {
            let error = resolver
                .resolve_name(reference)
                .expect_err("not a set workflow");
            assert!(
                matches!(error, ResolveError::NotFound { .. }),
                "{reference}: {error}"
            );
        }
        assert!(
            resolver.resolve_name("team/template").is_err(),
            "a qualified name never reaches the built-ins"
        );
    }

    #[test]
    fn a_set_gate_watches_its_own_queue_and_a_local_gate_names_a_set_queue_qualified() {
        let root = TempRoot::new();
        write(
            root.path(),
            "sets/team/workflows/own.yaml",
            &workflow("Own", "review"),
        );
        write(
            root.path(),
            "sets/team/workflows/other.yaml",
            &workflow("Other", "triage"),
        );
        write(
            root.path(),
            "sets/team/queues/review.yaml",
            "automations: []\n",
        );
        write(
            root.path(),
            "workflows/local.yaml",
            &workflow("Local", "team/review"),
        );
        write(
            root.path(),
            "workflows/plain.yaml",
            &workflow("Plain", "review"),
        );

        assert_eq!(sealed_queue(root.path(), "team/own"), "team/review");
        assert_eq!(sealed_queue(root.path(), "team/other"), "triage");
        assert_eq!(sealed_queue(root.path(), "local"), "team/review");
        let plain = resolver(root.path())
            .resolve_name("plain")
            .expect("resolves")
            .load()
            .expect_err("the local catalogue names a set queue qualified")
            .to_string();
        assert!(plain.ends_with("qualified name: team/review"), "{plain}");
    }

    #[test]
    fn a_workflow_resolves_its_repositories_by_the_rules_of_catalog_sets() {
        let root = TempRoot::new();
        let on = |repository: &str| {
            format!(
                "schema: v2\nname: on\nversion: 1\nglobals:\n  workspaces:\n    \
                 code: {{ primary: true, repository: {repository} }}\n\
                 states:\n  done:\n    description: done\nterminal_states:\n  done: completed\n"
            )
        };
        let entry = "url: https://git.example.com/api.git\n";
        write(root.path(), "sets/team/workflows/own.yaml", &on("api"));
        write(root.path(), "sets/team/workflows/other.yaml", &on("web"));
        write(
            root.path(),
            "sets/team/workflows/prefixed.yaml",
            &on("team/api"),
        );
        write(root.path(), "sets/team/repositories/api.yaml", entry);
        write(root.path(), "workflows/local.yaml", &on("team/api"));
        write(root.path(), "workflows/plain.yaml", &on("api"));
        let load = |name: &str| {
            resolver(root.path())
                .resolve_name(name)
                .expect("resolves")
                .load()
                .map_err(|error| error.to_string())
        };
        let sealed_repository = |name: &str| {
            let definition = load(name).expect("loads");
            match &definition
                .primary_repository()
                .expect("a repository")
                .source
            {
                RepositorySource::Git { repository } => repository.clone(),
                other => panic!("a registered repository expected, got {other:?}"),
            }
        };

        assert_eq!(sealed_repository("team/own"), "team/api");
        assert_eq!(sealed_repository("team/other"), "web");
        assert_eq!(sealed_repository("local"), "team/api");
        let prefixed = load("team/prefixed").expect_err("a set names no prefix");
        assert!(prefixed.contains("chosen by the instance"), "{prefixed}");
        let plain = load("plain").expect_err("the local catalogue names it qualified");
        assert!(plain.ends_with("qualified name: team/api"), "{plain}");
    }
}
