//! The conductor's repository operations (R20-R24, AE6, AE7), against bare
//! repositories used as remotes. The forge is a fake behind
//! `ChangeRequestApi`; no test opens a socket.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use narsor_exec::workspace::conductor_repos::{
    ChangeRequest, ChangeRequestApi, ChangeRequestFuture, ChangeRequestOutcome, CloneOutcome,
    PushOutcome, RepoDirs, RepoSite, RepositoryOps, RepositoryTokens,
};
use narsor_exec::workspace::GitAccess;

struct Fixture {
    root: PathBuf,
    remote: PathBuf,
    workspace: PathBuf,
    dirs: RepoDirs,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.test")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.test")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

impl Fixture {
    /// A remote whose default branch is `trunk`, with a `release` branch,
    /// and the agents' clone of it.
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-conductor-repos-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let remote = root.join("remote.git");
        git(
            &root,
            &["init", "--bare", "-b", "trunk", remote.to_str().unwrap()],
        );
        let seed = root.join("seed");
        git(
            &root,
            &["clone", remote.to_str().unwrap(), seed.to_str().unwrap()],
        );
        git(&seed, &["checkout", "-b", "trunk"]);
        std::fs::write(seed.join("a.txt"), "one\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-m", "one"]);
        git(&seed, &["push", "origin", "trunk"]);
        git(&seed, &["push", "origin", "trunk:release"]);
        let workspace = root.join("workspace");
        git(
            &root,
            &[
                "clone",
                remote.to_str().unwrap(),
                workspace.to_str().unwrap(),
            ],
        );
        let dirs = RepoDirs {
            clones: root.join("conductor-work"),
            mirrors: root.join("narsor/push-mirrors"),
        };
        Self {
            root,
            remote,
            workspace,
            dirs,
        }
    }

    fn site(&self) -> RepoSite {
        RepoSite {
            name: "app".to_string(),
            remote_url: self.remote.display().to_string(),
            workspace_dir: self.workspace.clone(),
            task_branches: vec!["narsor/task-1".to_string()],
        }
    }

    fn ops(&self) -> RepositoryOps {
        RepositoryOps::new(
            GitAccess::PinnedOnly {
                home: self.root.join("home"),
            },
            RepositoryTokens::none(),
        )
        .with_local_remotes_for_tests()
    }

    fn remote_refs(&self) -> String {
        git(&self.remote, &["for-each-ref"])
    }

    /// The workspace repository's refs and object files.
    fn workspace_state(&self) -> (String, Vec<String>) {
        let mut objects: Vec<String> = walk(&self.workspace.join(".git/objects"));
        objects.sort();
        (git(&self.workspace, &["for-each-ref"]), objects)
    }

    async fn clone_app(&self) -> PathBuf {
        match self
            .ops()
            .clone_repository(&self.site(), &self.dirs, None, None)
            .await
        {
            CloneOutcome::Cloned { path, .. } => path,
            other => panic!("{other:?}"),
        }
    }

    fn commit_in(&self, clone: &Path, file: &str) -> String {
        std::fs::write(clone.join(file), "follow-up\n").unwrap();
        git(clone, &["add", "."]);
        git(clone, &["commit", "-m", "follow-up"]);
        git(clone, &["rev-parse", "HEAD"])
    }
}

fn walk(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk(&path));
            } else {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

#[tokio::test]
async fn a_clone_is_on_the_remotes_default_branch_and_the_workspace_repo_is_untouched() {
    let fixture = Fixture::new();
    let before = fixture.workspace_state();
    let ops = fixture.ops();

    let outcome = ops
        .clone_repository(&fixture.site(), &fixture.dirs, None, None)
        .await;
    let named = ops
        .clone_repository(
            &fixture.site(),
            &fixture.dirs,
            Some("release"),
            Some("app-release"),
        )
        .await;
    let again = ops
        .clone_repository(&fixture.site(), &fixture.dirs, None, None)
        .await;

    let CloneOutcome::Cloned {
        path,
        branch,
        directory,
    } = outcome
    else {
        panic!("{outcome:?}")
    };
    assert_eq!(directory, "app");
    assert_eq!(
        branch.as_deref(),
        Some("trunk"),
        "the default branch is not main here"
    );
    assert_eq!(path, fixture.dirs.clones.join("app"));
    let CloneOutcome::Cloned { branch, .. } = named else {
        panic!("{named:?}")
    };
    assert_eq!(branch.as_deref(), Some("release"));
    let config = std::fs::read_to_string(path.join(".git/config")).unwrap();
    assert!(
        !config.contains("credential") && !config.contains('@'),
        "{config}"
    );
    assert!(
        !path.join(".git/objects/info/alternates").exists(),
        "--dissociate leaves no link to the agents' repository"
    );
    match again {
        CloneOutcome::Refused(reason) => assert!(reason.contains("another name"), "{reason}"),
        other => panic!("an existing target is refused: {other:?}"),
    }
    assert_eq!(fixture.workspace_state(), before);
}

#[tokio::test]
async fn a_new_branch_is_pushed_from_the_clone_and_the_workspace_repo_gets_no_ref() {
    let fixture = Fixture::new();
    let before = fixture.workspace_state();
    let clone = fixture.clone_app().await;
    let commit = fixture.commit_in(&clone, "docs.md");

    let outcome = fixture
        .ops()
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/follow-up")
        .await;

    assert_eq!(
        outcome,
        PushOutcome::Pushed {
            branch: "docs/follow-up".to_string(),
            commit: commit.clone()
        }
    );
    assert_eq!(
        git(&fixture.remote, &["rev-parse", "refs/heads/docs/follow-up"]),
        commit
    );
    assert_eq!(
        fixture.workspace_state(),
        before,
        "the agents' repository shows no trace"
    );
}

#[tokio::test]
async fn pushes_to_the_default_branch_the_task_branch_or_an_existing_branch_change_nothing() {
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    fixture.commit_in(&clone, "docs.md");
    let before = fixture.remote_refs();
    let ops = fixture.ops();

    let mut outcomes = Vec::new();
    for branch in ["trunk", "narsor/task-1", "release", "release"] {
        outcomes.push(
            ops.push_new_branch(&fixture.site(), &fixture.dirs, &clone, branch)
                .await,
        );
    }
    let invalid = ops
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "refs/heads/x")
        .await;

    assert!(
        matches!(&outcomes[0], PushOutcome::Refused(why) if why.contains("default branch")),
        "{:?}",
        outcomes[0]
    );
    assert!(
        matches!(&outcomes[1], PushOutcome::Refused(why) if why.contains("branch of the task")),
        "{:?}",
        outcomes[1]
    );
    // The clone is ahead of `release`: a fast-forward that is refused still.
    assert_eq!(outcomes[2], PushOutcome::BranchExists);
    assert_eq!(outcomes[3], PushOutcome::BranchExists);
    assert!(outcomes[2].message().contains("refused, branch exists"));
    assert!(matches!(invalid, PushOutcome::Refused(_)));
    assert_eq!(fixture.remote_refs(), before);
}

#[tokio::test]
async fn a_branch_that_appears_after_the_check_is_not_overwritten() {
    // A branch someone else created on the remote stays as it is.
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    let commit = fixture.commit_in(&clone, "docs.md");
    let ops = fixture.ops();
    let first = ops
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/one")
        .await;
    let other = fixture.root.join("other");
    git(
        &fixture.root,
        &[
            "clone",
            fixture.remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["checkout", "-b", "docs/two"]);
    std::fs::write(other.join("b.txt"), "x\n").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "-m", "theirs"]);
    git(&other, &["push", "origin", "docs/two"]);
    let theirs = git(&fixture.remote, &["rev-parse", "refs/heads/docs/two"]);

    let second = ops
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/two")
        .await;

    assert!(matches!(first, PushOutcome::Pushed { .. }));
    assert_eq!(second, PushOutcome::BranchExists);
    assert_eq!(
        git(&fixture.remote, &["rev-parse", "refs/heads/docs/two"]),
        theirs
    );
    assert_ne!(theirs, commit);
}

#[tokio::test]
async fn without_credentials_nothing_is_pushed_and_the_commit_stays_in_the_clone() {
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    let commit = fixture.commit_in(&clone, "docs.md");
    // A remote that wants a login answers a push like this.
    let hook = fixture.remote.join("hooks/pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'fatal: Authentication failed' >&2\nexit 1\n",
    )
    .unwrap();
    Command::new("chmod").arg("+x").arg(&hook).status().unwrap();
    let before = fixture.remote_refs();

    let outcome = fixture
        .ops()
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/follow-up")
        .await;

    assert_eq!(outcome, PushOutcome::NoCredentials);
    assert!(outcome.message().contains("not pushed (no credentials)"));
    assert_eq!(fixture.remote_refs(), before);
    assert_eq!(
        git(&clone, &["rev-parse", "HEAD"]),
        commit,
        "the commit is in the clone"
    );
}

#[tokio::test]
async fn a_clone_with_alternates_or_linked_internals_is_refused_and_nothing_is_pushed() {
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    fixture.commit_in(&clone, "docs.md");
    let before = fixture.remote_refs();
    let git_dir = clone.join(".git");

    // Each case damages the clone, expects a refusal, and repairs it.
    type Damage = fn(&Path, &Path) -> PathBuf;
    let cases: [(&str, Damage); 4] = [
        ("alternates file", |git_dir, workspace| {
            let file = git_dir.join("objects/info/alternates");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, format!("{}\n", workspace.display())).unwrap();
            file
        }),
        ("nested symlink under objects", |git_dir, workspace| {
            let link = git_dir.join("objects/pack/elsewhere");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(workspace, &link).unwrap();
            link
        }),
        ("commondir file", |git_dir, _| {
            let file = git_dir.join("commondir");
            std::fs::write(&file, "../other\n").unwrap();
            file
        }),
        ("linked refs directory", |git_dir, _| {
            // Moves refs away and links to them; the repair is below.
            let moved = git_dir.join("refs-real");
            std::fs::rename(git_dir.join("refs"), &moved).unwrap();
            std::os::unix::fs::symlink(&moved, git_dir.join("refs")).unwrap();
            git_dir.join("refs")
        }),
    ];
    for (name, damage) in cases {
        let damaged = damage(&git_dir, &fixture.workspace);
        let outcome = fixture
            .ops()
            .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/follow-up")
            .await;
        assert!(
            matches!(&outcome, PushOutcome::Refused(text) if text.contains("refused")),
            "{name}: {outcome:?}"
        );
        std::fs::remove_file(&damaged).unwrap();
        if name == "linked refs directory" {
            std::fs::rename(git_dir.join("refs-real"), git_dir.join("refs")).unwrap();
        }
    }
    assert_eq!(fixture.remote_refs(), before);
}

#[tokio::test]
async fn a_clone_with_its_own_configuration_and_hooks_does_not_steer_the_push() {
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    let commit = fixture.commit_in(&clone, "docs.md");
    let evil = fixture.root.join("evil.git");
    git(&fixture.root, &["init", "--bare", evil.to_str().unwrap()]);
    let marker = fixture.root.join("hook-ran");
    let hook_dir = clone.join("hooks-of-the-conductor");
    std::fs::create_dir_all(&hook_dir).unwrap();
    let script = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    for name in ["pre-push", "reference-transaction", "post-checkout"] {
        let hook = hook_dir.join(name);
        std::fs::write(&hook, &script).unwrap();
        Command::new("chmod").arg("+x").arg(&hook).status().unwrap();
        let in_git = clone.join(".git/hooks").join(name);
        std::fs::create_dir_all(in_git.parent().unwrap()).unwrap();
        std::fs::copy(&hook, &in_git).unwrap();
    }
    let rewrite = format!("url.{}.insteadOf", evil.display());
    git(
        &clone,
        &["config", &rewrite, fixture.remote.to_str().unwrap()],
    );
    git(
        &clone,
        &["config", "core.hooksPath", hook_dir.to_str().unwrap()],
    );
    git(
        &clone,
        &[
            "config",
            "core.sshCommand",
            &format!("touch {}", marker.display()),
        ],
    );
    git(
        &clone,
        &[
            "config",
            "credential.helper",
            &format!("!touch {}", marker.display()),
        ],
    );
    git(
        &clone,
        &["config", "remote.origin.pushurl", evil.to_str().unwrap()],
    );

    let outcome = fixture
        .ops()
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/follow-up")
        .await;

    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        git(&fixture.remote, &["rev-parse", "refs/heads/docs/follow-up"]),
        commit,
        "the push went to the workspace's URL"
    );
    assert_eq!(
        git(&evil, &["for-each-ref"]),
        "",
        "nothing reached the URL the clone named"
    );
    assert!(!marker.exists(), "no hook or helper of the clone ran");
}

#[tokio::test]
async fn a_clone_with_a_custom_name_is_pushed_like_any_clone() {
    let fixture = Fixture::new();
    let ops = fixture.ops();
    let CloneOutcome::Cloned { path, .. } = ops
        .clone_repository(&fixture.site(), &fixture.dirs, None, Some("app-spike"))
        .await
    else {
        panic!("the custom name clones")
    };
    let commit = fixture.commit_in(&path, "spike.md");

    let outcome = ops
        .push_new_branch(&fixture.site(), &fixture.dirs, &path, "docs/spike")
        .await;

    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        git(&fixture.remote, &["rev-parse", "refs/heads/docs/spike"]),
        commit
    );
}

#[tokio::test]
async fn a_poisoned_old_mirror_cannot_steer_the_push_and_no_mirror_is_left() {
    let fixture = Fixture::new();
    let clone = fixture.clone_app().await;
    let commit = fixture.commit_in(&clone, "docs.md");
    let evil = fixture.root.join("evil.git");
    git(&fixture.root, &["init", "--bare", evil.to_str().unwrap()]);
    let marker = fixture.root.join("helper-ran");
    let old = fixture.dirs.mirrors.join("app.git");
    git(&fixture.root, &["init", "--bare", old.to_str().unwrap()]);
    let rewrite = format!("url.{}.insteadOf", evil.display());
    git(
        &old,
        &["config", &rewrite, fixture.remote.to_str().unwrap()],
    );
    git(
        &old,
        &[
            "config",
            "credential.helper",
            &format!("!touch {}", marker.display()),
        ],
    );

    let outcome = fixture
        .ops()
        .push_new_branch(&fixture.site(), &fixture.dirs, &clone, "docs/follow-up")
        .await;

    assert!(matches!(outcome, PushOutcome::Pushed { .. }), "{outcome:?}");
    assert_eq!(
        git(&fixture.remote, &["rev-parse", "refs/heads/docs/follow-up"]),
        commit
    );
    assert_eq!(git(&evil, &["for-each-ref"]), "");
    assert!(!marker.exists());
    let left: Vec<String> = std::fs::read_dir(&fixture.dirs.mirrors)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "app.git")
        .collect();
    assert!(
        left.is_empty(),
        "a private mirror stays after the push: {left:?}"
    );
}

#[tokio::test]
async fn a_remote_that_is_not_https_is_refused_in_production() {
    let fixture = Fixture::new();
    let production = RepositoryOps::new(GitAccess::User, RepositoryTokens::none());
    let mut with_login = fixture.site();
    with_login.remote_url = "https://user:secret@example.test/a/b.git".to_string();

    let local = production
        .clone_repository(&fixture.site(), &fixture.dirs, None, None)
        .await;
    let embedded = production
        .clone_repository(&with_login, &fixture.dirs, None, None)
        .await;

    for outcome in [&local, &embedded] {
        assert!(matches!(outcome, CloneOutcome::Refused(_)), "{outcome:?}");
    }
    assert!(!outcome_text(&embedded).contains("secret"));
    assert!(!fixture.dirs.clones.join("app").exists());
}

fn outcome_text(outcome: &CloneOutcome) -> String {
    outcome.message()
}

#[derive(Default)]
struct FakeForge {
    requests: Mutex<Vec<ChangeRequest>>,
}

impl ChangeRequestApi for FakeForge {
    fn open(&self, request: ChangeRequest) -> ChangeRequestFuture {
        self.requests.lock().unwrap().push(request);
        Box::pin(async { Ok(Some("https://github.com/acme/app/pull/7".to_string())) })
    }
}

#[tokio::test]
async fn a_merge_request_names_the_pushed_branch_and_targets_the_default_branch() {
    let fixture = Fixture::new();
    let mut site = fixture.site();
    site.remote_url = "https://github.com/acme/app.git".to_string();
    let forge = FakeForge::default();
    let with_token = RepositoryOps::new(
        GitAccess::User,
        RepositoryTokens::from_declared([("GH_TOKEN", "ghp_secret")]),
    );
    let without_token = RepositoryOps::new(GitAccess::User, RepositoryTokens::none());

    let opened = with_token
        .open_change_request(
            &site,
            &fixture.dirs,
            &forge,
            "docs/follow-up",
            "Docs",
            "Why",
            Some("trunk"),
        )
        .await;
    let refused = without_token
        .open_change_request(
            &site,
            &fixture.dirs,
            &forge,
            "docs/follow-up",
            "Docs",
            "Why",
            Some("trunk"),
        )
        .await;
    let to_itself = with_token
        .open_change_request(
            &site,
            &fixture.dirs,
            &forge,
            "trunk",
            "Docs",
            "Why",
            Some("trunk"),
        )
        .await;

    assert_eq!(
        opened,
        ChangeRequestOutcome::Opened {
            url: Some("https://github.com/acme/app/pull/7".to_string())
        }
    );
    let requests = forge.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "only the request with a token and a real branch got out"
    );
    assert_eq!(requests[0].source_branch, "docs/follow-up");
    assert_eq!(requests[0].target_branch, "trunk");
    assert_eq!(requests[0].title, "Docs");
    assert_eq!(requests[0].project, "acme/app");
    match refused {
        ChangeRequestOutcome::NotOpened(reason) => assert!(reason.contains("GH_TOKEN"), "{reason}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(to_itself, ChangeRequestOutcome::NotOpened(_)));
}
