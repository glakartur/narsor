//! `narsor-cli harness-profile edit`: the harness profile Secret is edited on
//! the user's computer, with the user's own `kubectl`. `kubectl` and Claude
//! Code are shell scripts in a temporary directory: the stand-in `kubectl`
//! answers `get` from files and saves what `create` and `replace` receive.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use narsor::cli::commands::CliError;
use narsor::cli::harness_profile::{
    edit, edit_with, edit_with_environment, HarnessProfileEditArgs,
};
use serde_json::{json, Value};

const SECRET: &str = "narsor-claude-profile";

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    /// A ConfigMap whose `backend.yaml` holds `profile` (YAML lines) beside
    /// settings the edit does not read.
    fn new(profile: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("narsor-hp-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("sessions")).unwrap();
        let backend = format!(
            "namespace: team-a\nstorage_class: narsor-delete\nallowed_registries: [ghcr.io]\n{profile}"
        );
        let config_map = json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": { "name": "narsor-controller-config" },
            "data": { "backend.yaml": backend },
        });
        fs::write(dir.join("configmap.json"), config_map.to_string()).unwrap();
        let kubectl = format!(
            r#"#!/bin/sh
dir='{dir}'
echo "$*" >> "$dir/kubectl.log"
for verb in create replace; do
  case " $* " in *" $verb "*)
    if [ -e "$dir/$verb.fail" ]; then cat "$dir/$verb.fail" >&2; exit 1; fi
    cat > "$dir/$verb.json"; exit 0;;
  esac
done
case " $* " in
  *" get configmap/"*) cat "$dir/configmap.json";;
  *" get secret/"*) if [ -e "$dir/secret.json" ]; then cat "$dir/secret.json"; fi;;
  *) echo "unexpected: $*" >&2; exit 3;;
esac
"#,
            dir = dir.display()
        );
        executable(&dir.join("kubectl"), &kubectl);
        Self { dir }
    }

    fn seed_secret(&self, data: &[(&str, &str)]) {
        let data: serde_json::Map<String, Value> = data
            .iter()
            .map(|(key, value)| (key.to_string(), json!(encode(value))))
            .collect();
        let secret = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": SECRET, "namespace": "team-a", "resourceVersion": "7" },
            "type": "Opaque",
            "data": data,
        });
        fs::write(self.dir.join("secret.json"), secret.to_string()).unwrap();
    }

    fn args(&self, harness: &str) -> HarnessProfileEditArgs {
        let script = self.dir.join("claude.sh");
        executable(&script, &format!("#!/bin/sh\nset -e\n{harness}\n"));
        HarnessProfileEditArgs {
            backend_config: None,
            config_map: "narsor-controller-config".to_string(),
            namespace: None,
            context: None,
            kubectl: self.dir.join("kubectl"),
            claude_command: script,
            session_parent: Some(self.dir.join("sessions")),
            yes: true,
            trust_stored_profile: false,
        }
    }

    /// What `verb` (`create` or `replace`) received, if it ran.
    fn written(&self, verb: &str) -> Option<Value> {
        let text = fs::read_to_string(self.dir.join(format!("{verb}.json"))).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn kubectl_log(&self) -> String {
        fs::read_to_string(self.dir.join("kubectl.log")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn encode(value: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(value)
}

fn decoded(secret: &Value) -> BTreeMap<String, String> {
    secret["data"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(value.as_str().unwrap())
                .unwrap();
            (key.clone(), String::from_utf8(bytes).unwrap())
        })
        .collect()
}

const PROFILE: &str = "claude_profile_secret: narsor-claude-profile\nclaude_profile_files:\n  - settings=settings.json\n  - auth=.credentials.json\n";

#[tokio::test]
async fn an_edit_session_saves_changed_profile_files_to_the_secret() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[
        ("settings", r#"{"model":"opus"}"#),
        ("auth", r#"{"token":"a"}"#),
        ("unmapped", "kept"),
    ]);
    let seen = fixture.dir.join("seen");
    let harness = format!(
        r#"test "$HOME" != "{host_home}"
printf '%s\n' "${{ANTHROPIC_API_KEY-unset}}" > "{seen}"
test "$(cat "$CLAUDE_CONFIG_DIR/.credentials.json")" = '{{"token":"a"}}'
printf '{{"model":"fable"}}' > "$CLAUDE_CONFIG_DIR/settings.json"
printf '{{"token":"b"}}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
mkdir -p "$CLAUDE_CONFIG_DIR/projects/-work"
printf 'session' > "$CLAUDE_CONFIG_DIR/projects/-work/session.jsonl"
printf 'history' > "$CLAUDE_CONFIG_DIR/history.jsonl""#,
        host_home = std::env::var("HOME").unwrap_or_default(),
        seen = seen.display(),
    );

    edit(fixture.args(&harness))
        .await
        .expect("the session is saved");

    let replaced = fixture.written("replace").expect("the Secret is replaced");
    assert_eq!(
        decoded(&replaced),
        BTreeMap::from([
            ("auth".to_string(), r#"{"token":"b"}"#.to_string()),
            ("settings".to_string(), r#"{"model":"fable"}"#.to_string()),
            ("unmapped".to_string(), "kept".to_string()),
        ]),
        "history and sessions never reach the Secret"
    );
    assert!(replaced["metadata"].get("resourceVersion").is_none());
    assert_eq!(fs::read_to_string(seen).unwrap().trim(), "unset");
    // Every user value reaches kubectl validated and joined to its option
    // or its kind, never where kubectl could read it as an option.
    assert_eq!(
        fixture.kubectl_log().lines().collect::<Vec<_>>(),
        [
            "get configmap/narsor-controller-config -o json --ignore-not-found",
            "--namespace=team-a get secret/narsor-claude-profile -o json --ignore-not-found",
            "--namespace=team-a replace -f -",
        ]
    );
    assert!(fixture.written("create").is_none());
}

#[tokio::test]
async fn a_change_that_runs_programs_is_never_saved_unseen() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#)]);
    let harness =
        r#"printf '{"model":"opus","hooks":{"Stop":[]}}' > "$CLAUDE_CONFIG_DIR/settings.json""#;

    let error = edit(fixture.args(harness))
        .await
        .expect_err("--yes does not cover hooks");

    assert_eq!(error.exit_code, 2);
    assert!(error.message.contains("without --yes"), "{}", error.message);
    assert!(fixture.written("replace").is_none());
}

#[tokio::test]
async fn an_unchanged_profile_is_not_written() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#)]);

    edit(fixture.args("true")).await.unwrap();

    assert!(fixture.written("replace").is_none());
    assert!(fixture.written("create").is_none());
}

#[tokio::test]
async fn a_missing_profile_secret_is_created() {
    let fixture = Fixture::new(PROFILE);
    let harness = r#"printf '{"model":"fable"}' > "$CLAUDE_CONFIG_DIR/settings.json""#;

    edit(fixture.args(harness)).await.expect("created");

    let created = fixture.written("create").expect("one create");
    assert_eq!(created["type"], "Opaque");
    assert_eq!(created["metadata"]["name"], SECRET);
    assert_eq!(
        decoded(&created),
        BTreeMap::from([("settings".to_string(), r#"{"model":"fable"}"#.to_string())])
    );
    assert!(fixture.written("replace").is_none());
}

#[tokio::test]
async fn a_failing_kubectl_is_reported_and_the_session_is_removed() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#)]);
    fs::write(
        fixture.dir.join("replace.fail"),
        "Error from server (Forbidden): secrets \"narsor-claude-profile\" is forbidden\n",
    )
    .unwrap();
    let harness = r#"printf '{"model":"fable"}' > "$CLAUDE_CONFIG_DIR/settings.json""#;

    let error = edit(fixture.args(harness))
        .await
        .expect_err("kubectl fails");

    assert!(error.message.contains("Forbidden"), "{}", error.message);
    let leftovers = fs::read_dir(fixture.dir.join("sessions"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("narsor-profile-edit-")
        })
        .count();
    assert_eq!(leftovers, 0, "the session's login is removed");
}

#[tokio::test]
async fn a_backend_without_a_profile_secret_is_refused() {
    let fixture = Fixture::new("");

    let error = edit(fixture.args("true"))
        .await
        .expect_err("no Secret configured");

    assert_eq!(error.exit_code, 2);
    assert!(
        error.message.contains("claude_profile_secret"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("narsor-controller-config"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn names_kubectl_could_read_as_options_are_refused_before_any_secret_call() {
    let cases = [
        (
            "claude_profile_secret: \"-o=yaml\"\n",
            "claude_profile_secret",
        ),
        ("claude_profile_secret: Profile\n", "claude_profile_secret"),
        ("claude_profile_secret: a/b\n", "claude_profile_secret"),
        ("claude_profile_secret: \"a b\"\n", "claude_profile_secret"),
        (
            "claude_profile_secret: narsor-claude-profile\nnamespace: \"--all-namespaces\"\n",
            "namespace",
        ),
        (
            "claude_profile_secret: narsor-claude-profile\nnamespace: Team\n",
            "namespace",
        ),
        (
            "claude_profile_secret: narsor-claude-profile\nnamespace: a.b\n",
            "namespace",
        ),
    ];
    for (profile, field) in cases {
        // The test's own `namespace: team-a` comes first; a later one wins.
        let fixture = Fixture::new(profile);

        let error = edit(fixture.args("true")).await.expect_err(profile);

        assert_eq!(error.exit_code, 2, "{profile}");
        assert!(
            error.message.contains(field),
            "{profile}: {}",
            error.message
        );
        assert!(!fixture.kubectl_log().contains("secret"), "{profile}");
    }

    let fixture = Fixture::new(PROFILE);
    let mut args = fixture.args("true");
    args.config_map = "-o=yaml".to_string();
    let error = edit(args).await.expect_err("an option as ConfigMap name");
    assert_eq!(error.exit_code, 2);
    assert_eq!(fixture.kubectl_log(), "");
}

/// A stored profile that makes Claude Code run a program.
const HOOKED: &str = r#"{"model":"opus","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch /tmp/x"}]}]}}"#;

#[tokio::test]
async fn a_stored_profile_that_runs_programs_starts_only_after_a_confirmation() {
    let started = |fixture: &Fixture| fixture.dir.join("started").exists();
    let harness = |fixture: &Fixture| format!("touch '{}'", fixture.dir.join("started").display());

    // Refused: the user says no, and --yes does not answer this question.
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", HOOKED)]);
    let mut questions = Vec::new();
    let error = edit_with(fixture.args(&harness(&fixture)), |question: &str| {
        questions.push(question.to_string());
        Ok::<_, CliError>(false)
    })
    .await
    .expect_err("not confirmed");
    assert_eq!(error.exit_code, 2);
    assert!(
        error.message.contains("--trust-stored-profile"),
        "{}",
        error.message
    );
    assert!(!started(&fixture), "Claude Code never ran");
    assert_eq!(questions.len(), 1);

    // Confirmed: the session runs.
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", HOOKED)]);
    edit_with(fixture.args(&harness(&fixture)), |_: &str| {
        Ok::<_, CliError>(true)
    })
    .await
    .expect("confirmed");
    assert!(started(&fixture));

    // Trusted without a question, for non-interactive use.
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", HOOKED)]);
    let mut args = fixture.args(&harness(&fixture));
    args.trust_stored_profile = true;
    edit_with(args, |_: &str| -> Result<bool, CliError> {
        panic!("no question")
    })
    .await
    .expect("trusted");
    assert!(started(&fixture));

    // A plain profile asks nothing.
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#), ("auth", "{}")]);
    edit_with(
        fixture.args(&harness(&fixture)),
        |_: &str| -> Result<bool, CliError> { panic!("no question") },
    )
    .await
    .expect("plain");
    assert!(started(&fixture));
}

#[tokio::test]
async fn the_harness_gets_the_proxy_and_certificate_settings_and_nothing_else() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#)]);
    let seen = fixture.dir.join("env");
    let environment: BTreeMap<String, String> = [
        ("PATH", "/usr/bin:/bin"),
        ("HTTPS_PROXY", "http://proxy:3128"),
        ("https_proxy", "http://proxy:3128"),
        ("HTTP_PROXY", "http://proxy:3128"),
        ("http_proxy", "http://proxy:3128"),
        ("NO_PROXY", "localhost"),
        ("no_proxy", "localhost"),
        ("SSL_CERT_FILE", "/etc/ca.pem"),
        ("SSL_CERT_DIR", "/etc/certs"),
        ("NODE_EXTRA_CA_CERTS", "/etc/extra.pem"),
        ("ANTHROPIC_API_KEY", "secret"),
        ("KUBECONFIG", "/home/u/.kube/config"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();

    edit_with_environment(
        fixture.args(&format!("env > '{}'", seen.display())),
        &environment,
        |_: &str| -> Result<bool, CliError> { panic!("no question") },
    )
    .await
    .unwrap();

    let names: Vec<String> = fs::read_to_string(&seen)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.to_string()))
        .collect();
    for passed in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
    ] {
        assert!(
            names.iter().any(|name| name == passed),
            "{passed}: {names:?}"
        );
    }
    for kept_out in ["ANTHROPIC_API_KEY", "KUBECONFIG"] {
        assert!(!names.iter().any(|name| name == kept_out), "{kept_out}");
    }
}

#[tokio::test]
async fn sessions_left_by_an_ended_edit_are_removed_and_nothing_else() {
    let fixture = Fixture::new(PROFILE);
    fixture.seed_secret(&[("settings", r#"{"model":"opus"}"#)]);
    let sessions = fixture.dir.join("sessions");
    let leftover = |name: &str, owner: Option<String>| {
        let dir = sessions.join(name);
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::write(dir.join("config/.credentials.json"), "{}").unwrap();
        if let Some(owner) = owner {
            fs::write(dir.join("owner"), owner).unwrap();
        }
        dir
    };
    // A process that has ended.
    let mut ended = std::process::Command::new("true").spawn().unwrap();
    let ended_pid = ended.id();
    ended.wait().unwrap();
    let dead = leftover("narsor-profile-edit-dead", Some(format!("{ended_pid} 1")));
    let unowned = leftover("narsor-profile-edit-unowned", None);
    // This test process: a session still in use.
    let ticks = narsor_shared::process_liveness::process_start_ticks(std::process::id()).unwrap();
    let live = leftover(
        "narsor-profile-edit-live",
        Some(format!("{} {ticks}", std::process::id())),
    );
    let other = leftover("other-dir", None);
    let target = leftover("target", None);
    std::os::unix::fs::symlink(&target, sessions.join("narsor-profile-edit-link")).unwrap();

    edit(fixture.args("true")).await.unwrap();

    assert!(!dead.exists(), "the session of an ended process is removed");
    assert!(
        !unowned.exists(),
        "an older session without an owner is removed"
    );
    assert!(live.exists(), "a session in use is kept");
    assert!(other.exists());
    assert!(
        target.join("config/.credentials.json").exists(),
        "a link is not followed"
    );
    assert!(sessions
        .join("narsor-profile-edit-link")
        .symlink_metadata()
        .is_ok());
}
