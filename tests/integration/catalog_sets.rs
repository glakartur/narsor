//! Shared catalog sets fetched with the real `git` from a bare repository on
//! disk: a tag stays at its commit while a branch moves, a URL beyond the
//! policy is refused before git runs, a private host reaches git, and a
//! large set is fetched whole.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use narsor_exec::catalog_sets::{
    FetchError, GitSetFetcher, SetFetcher, SetGitFiles, SetSync, SyncTrigger,
};
use narsor_exec::domain::catalog_set::RegisteredSet;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("narsor-catalog-sets-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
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

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A work repository with a set file and one workflow on `main`, tagged
/// `v1`, and its bare clone. Returns (work, bare).
fn set_repository(root: &Path) -> (PathBuf, PathBuf) {
    let work = root.join("work");
    let bare = root.join("origin.git");
    fs::create_dir_all(work.join("flows")).unwrap();
    fs::write(
        work.join("narsor-set.yaml"),
        "name: Team tools\nworkflows: [flows/review.yaml]\n",
    )
    .unwrap();
    fs::write(work.join("flows/review.yaml"), "version: one\n").unwrap();
    git(&work, &["init", "--quiet", "--initial-branch=main"]);
    git(&work, &["add", "."]);
    git(&work, &["commit", "--quiet", "-m", "first"]);
    git(&work, &["tag", "-a", "v1", "-m", "v1"]);
    git(
        root,
        &[
            "clone",
            "--quiet",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    (work, bare)
}

fn registered(prefix: &str, url: &Path, git_ref: Option<&str>) -> RegisteredSet {
    RegisteredSet {
        prefix: prefix.into(),
        url: url.to_str().unwrap().into(),
        git_ref: git_ref.map(str::to_owned),
        file: "narsor-set.yaml".into(),
        secret: None,
        credentials: Vec::new(),
    }
}

fn local_sync(root: &Path, fetcher: GitSetFetcher) -> SetSync {
    SetSync::new(
        root.join("catalog"),
        Arc::new(fetcher),
        None,
        root.join("status"),
    )
}

fn set_git(root: &Path) -> SetGitFiles {
    SetGitFiles::under(&root.join("set-git"))
}

fn now() -> DateTime<Utc> {
    "2026-12-19T10:00:00Z".parse().unwrap()
}

#[test]
fn a_tag_ref_stays_at_its_commit_while_a_branch_ref_moves() {
    let root = TempRoot::new();
    let (work, bare) = set_repository(root.path());
    let first = git(&work, &["rev-parse", "HEAD"]);
    let sync = local_sync(
        root.path(),
        GitSetFetcher::for_local_tests(set_git(root.path())),
    );
    let pinned = registered("pinned", &bare, Some("v1"));
    let moving = registered("moving", &bare, Some("main"));
    for set in [&pinned, &moving] {
        let status = sync.sync_one(set, now(), SyncTrigger::Start).unwrap();
        assert!(status.problems.is_empty(), "{status:?}");
    }

    fs::write(work.join("flows/review.yaml"), "version: two\n").unwrap();
    git(&work, &["commit", "--quiet", "-am", "second"]);
    let second = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "--quiet", bare.to_str().unwrap(), "main"]);
    let later = now() + Duration::hours(25);
    for set in [&pinned, &moving] {
        let status = sync.sync_one(set, later, SyncTrigger::Schedule).unwrap();
        assert!(status.problems.is_empty(), "{status:?}");
    }

    let commit = |prefix: &str| sync.store().current(prefix).unwrap().unwrap().commit;
    let workflow = |prefix: &str| {
        fs::read_to_string(
            root.path()
                .join("catalog/sets")
                .join(prefix)
                .join("workflows/review.yaml"),
        )
        .unwrap()
    };
    assert_eq!(commit("pinned"), first);
    assert_eq!(workflow("pinned"), "version: one\n");
    assert_eq!(commit("moving"), second);
    assert_eq!(workflow("moving"), "version: two\n");
}

#[test]
fn a_url_beyond_the_policy_is_refused_before_git_runs() {
    let root = TempRoot::new();
    let fetcher = GitSetFetcher::new(set_git(root.path()));
    for url in [
        "http://bot:s3cr3t@git.example.com/team/catalog.git",
        "file:///srv/team/catalog.git",
        "/srv/team/catalog.git",
        "git://git.example.com/team/catalog.git",
    ] {
        let target = root.path().join("target");
        fs::create_dir_all(&target).unwrap();

        let error = fetcher.fetch(url, None, None, &target).unwrap_err();

        assert!(matches!(error, FetchError::Refused(_)), "{url}: {error:?}");
        assert!(!error.to_string().contains("s3cr3t"), "{error}");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0, "{url}: git ran");
    }
}

#[test]
fn a_url_on_this_machine_or_its_network_reaches_git() {
    // Port 1 refuses at once: git runs and fails, it is not refused before.
    let root = TempRoot::new();
    let fetcher = GitSetFetcher::new(set_git(root.path()));
    for url in [
        "https://127.0.0.1:1/team/catalog.git",
        "ssh://git@127.0.0.1:1/team/catalog.git",
    ] {
        let target = root.path().join(format!("target-{}", url.len()));
        fs::create_dir_all(&target).unwrap();

        let error = fetcher.fetch(url, None, None, &target).unwrap_err();

        assert!(matches!(error, FetchError::Failed(_)), "{url}: {error:?}");
        assert!(target.join(".git").exists(), "{url}: git did not run");
    }
}

#[test]
fn a_set_larger_than_the_old_size_limit_is_fetched_whole() {
    // One commit with 101 MiB of zeros: small as a pack, large at checkout.
    let root = TempRoot::new();
    let (work, bare) = set_repository(root.path());
    fs::write(work.join("flows/large.bin"), vec![0u8; 101 * 1024 * 1024]).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "--quiet", "-m", "large"]);
    git(&work, &["push", "--quiet", bare.to_str().unwrap(), "main"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let sync = local_sync(
        root.path(),
        GitSetFetcher::for_local_tests(set_git(root.path())),
    );

    let status = sync
        .sync_one(&registered("team", &bare, None), now(), SyncTrigger::Start)
        .unwrap();

    assert!(status.problems.is_empty(), "{status:?}");
    assert_eq!(sync.store().current("team").unwrap().unwrap().commit, head);
    let leftovers = fs::read_dir(sync.store().fetch_dir())
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "the fetch folder is removed");
}
