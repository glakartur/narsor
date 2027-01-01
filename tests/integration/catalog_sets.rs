//! Shared catalog sets fetched with the real `git` from a bare repository on
//! disk: a tag stays at its commit while a branch moves, a URL beyond the
//! policy is refused before git runs, a private host reaches git, and a
//! large set is fetched whole. The egress entries of a set reach the
//! server's catalogue only with an approval.
//!
//! The tests of the owner's access use the real transport `ssh`: the SSH
//! command of the owner is a script that runs the command of the remote side
//! on this computer, against a real bare repository.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use narsor_catalog::git::owner::{needed_an_answer, OwnerGit, Prompts};
use narsor_exec::catalog_sets::{FetchError, GitSetFetcher, SetFetcher, SetSync};
use narsor_exec::domain::catalog_set::RegisteredSet;
use narsor_exec::domain::task_egress::EgressEntry;

use crate::catalogue_approval::{
    fetch_set, fill_with_set, write, Computer, Instance, SetRepository,
};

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
        local_files: Default::default(),
    }
}

fn local_sync(root: &Path, fetcher: GitSetFetcher) -> SetSync {
    SetSync::new(root.join("catalog"), Arc::new(fetcher))
}

fn now() -> DateTime<Utc> {
    "2026-12-19T10:00:00Z".parse().unwrap()
}

#[test]
fn a_tag_ref_stays_at_its_commit_while_a_branch_ref_moves() {
    let root = TempRoot::new();
    let (work, bare) = set_repository(root.path());
    let first = git(&work, &["rev-parse", "HEAD"]);
    let sync = local_sync(root.path(), GitSetFetcher::for_local_tests());
    let pinned = registered("pinned", &bare, Some("v1"));
    let moving = registered("moving", &bare, Some("main"));
    for set in [&pinned, &moving] {
        sync.sync_one(set, now()).unwrap();
    }

    fs::write(work.join("flows/review.yaml"), "version: two\n").unwrap();
    git(&work, &["commit", "--quiet", "-am", "second"]);
    let second = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "--quiet", bare.to_str().unwrap(), "main"]);
    for set in [&pinned, &moving] {
        sync.sync_one(set, now()).unwrap();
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

#[tokio::test]
async fn egress_entries_of_a_set_reach_the_catalogue_only_after_approval() {
    let root = TempRoot::new();
    let instance = Instance::start(root.path().join("server")).await;
    let repository = SetRepository::new(root.path());
    let owner = Computer::at(
        root.path(),
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    fill_with_set(&owner);
    fetch_set(&owner).await;
    owner.approve_all().await;

    let set_file = "name: Team tools\nworkflows: [flows/review.yaml]\n\
                    components: [components/lint]\negress: [{host: pypi.org}]\n";
    write(&repository.dir, "narsor-set.yaml", set_file);
    repository.commit();
    let fetched = owner
        .client
        .check(narsor_catalog_client::Prompts::Never)
        .await
        .unwrap();
    assert_eq!(fetched.problems, []);
    assert_eq!(instance.snapshot().set_egress_entries(), []);

    owner.approve_all().await;

    let pypi = EgressEntry::Host {
        host: "pypi.org".to_string(),
        ports: None,
    };
    assert_eq!(
        instance.snapshot().set_egress_entries(),
        [("team".to_string(), pypi)]
    );
}

#[test]
fn a_url_beyond_the_policy_is_refused_before_git_runs() {
    let root = TempRoot::new();
    let fetcher = GitSetFetcher::with_owner_access(Prompts::Never);
    for url in [
        "http://bot:s3cr3t@git.example.com/team/catalog.git",
        "file:///srv/team/catalog.git",
        "/srv/team/catalog.git",
        "git://git.example.com/team/catalog.git",
    ] {
        let target = root.path().join("target");
        fs::create_dir_all(&target).unwrap();

        let error = fetcher.fetch(url, None, &target).unwrap_err();

        assert!(matches!(error, FetchError::Refused(_)), "{url}: {error:?}");
        assert!(!error.to_string().contains("s3cr3t"), "{error}");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0, "{url}: git ran");
    }
}

#[test]
fn a_url_on_this_machine_or_its_network_reaches_git() {
    as_owner(
        "a_url_on_this_machine_or_its_network_reaches_git",
        |_| (String::new(), Vec::new()),
        |root| {
            // Port 1 refuses at once: git runs and fails, it is not refused before.
            let fetcher = GitSetFetcher::with_owner_access(Prompts::Never);
            for url in [
                "https://127.0.0.1:1/team/catalog.git",
                "ssh://git@127.0.0.1:1/team/catalog.git",
            ] {
                let target = root.join(format!("target-{}", url.len()));
                fs::create_dir_all(&target).unwrap();

                let error = fetcher.fetch(url, None, &target).unwrap_err();

                assert!(matches!(error, FetchError::Failed(_)), "{url}: {error:?}");
                assert!(target.join(".git").exists(), "{url}: git did not run");
            }
        },
    );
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
    let sync = local_sync(root.path(), GitSetFetcher::for_local_tests());

    sync.sync_one(&registered("team", &bare, None), now())
        .unwrap();

    assert_eq!(sync.store().current("team").unwrap().unwrap().commit, head);
    let leftovers = fs::read_dir(sync.store().fetch_dir())
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "the fetch folder is removed");
}

/// The folder of an [`as_owner`] test, for the process that runs its body.
const OWNER_ROOT: &str = "NARSOR_TEST_OWNER_ROOT";

/// Runs `body` in a process of its own, as an owner with the git setup that
/// `setup` returns: the text of their `~/.gitconfig` and more variables. A
/// fetch reads the environment of its process, and the threads of a test
/// binary share one; so the test starts itself again, and the setup of the
/// developer is never read.
fn as_owner(
    test: &str,
    setup: impl FnOnce(&Path) -> (String, Vec<(&'static str, String)>),
    body: impl FnOnce(&Path),
) {
    if let Some(root) = std::env::var_os(OWNER_ROOT) {
        return body(Path::new(&root));
    }
    let root = TempRoot::new();
    set_repository(root.path());
    script(
        root.path(),
        "ssh.sh",
        // `-G` is how git asks whether this is OpenSSH.
        "echo \"$@\" >> ROOT/ssh.log\ncase \" $* \" in *\" -G \"*) exit 0 ;; esac\n\
         for last; do :; done\nexec sh -c \"$last\"\n",
    );
    let home = root.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let (config, variables) = setup(root.path());
    fs::write(home.join(".gitconfig"), config).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if ["GIT_", "SSH_", "XDG_"]
            .iter()
            .any(|own| name.starts_with(own))
        {
            child.env_remove(name);
        }
    }
    let output = child
        .args(["--exact", &format!("catalog_sets::{test}"), "--nocapture"])
        .env(OWNER_ROOT, root.path())
        .env("HOME", &home)
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .envs(variables)
        .output()
        .expect("run the test again");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "no test '{test}' ran: {text}");
}

/// An executable script `name` below `root`; `ROOT` in it is `root`.
fn script(root: &Path, name: &str, text: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = root.join(name);
    let text = text.replace("ROOT", root.to_str().unwrap());
    fs::write(&path, format!("#!/bin/sh\n{text}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A script that shows in `ran` that it ran.
fn trap(root: &Path, name: &str) -> String {
    let path = script(root, name, &format!("echo {name} >> ROOT/ran\ncat\n"));
    path.to_str().unwrap().to_string()
}

fn origin_url(root: &Path) -> PathBuf {
    PathBuf::from(format!(
        "ssh://git@git.example.com{}",
        root.join("origin.git").display()
    ))
}

fn owner_sync(root: &Path, prompts: Prompts) -> SetSync {
    local_sync(root, GitSetFetcher::with_owner_access(prompts))
}

#[test]
fn a_background_fetch_uses_the_ssh_command_of_the_owner_in_batch_mode() {
    as_owner(
        "a_background_fetch_uses_the_ssh_command_of_the_owner_in_batch_mode",
        |root| {
            let ssh = root.join("ssh.sh");
            let config = format!("[core]\n\tsshCommand = {} -o User=ann\n", ssh.display());
            // A client that a hook of another repository starts.
            (config, vec![("GIT_DIR", "/nowhere".into())])
        },
        |root| {
            let mut set = registered("team", &origin_url(root), Some("v1"));
            // The name of a secret changes nothing: the access is the owner's.
            set.secret = Some("team-git".into());

            owner_sync(root, Prompts::Never)
                .sync_one(&set, now())
                .unwrap();

            let sync = owner_sync(root, Prompts::Never);
            let copy = sync.store().current("team").unwrap().unwrap();
            assert_eq!(
                copy.commit,
                fs::read_to_string(root.join("work/.git/refs/heads/main"))
                    .unwrap()
                    .trim()
            );
            assert_eq!(
                fs::read_to_string(root.join("catalog/sets/team/workflows/review.yaml")).unwrap(),
                "version: one\n"
            );
            let calls = fs::read_to_string(root.join("ssh.log")).unwrap();
            let fetch = calls.lines().last().unwrap();
            assert!(
                fetch.starts_with("-o User=ann -o BatchMode=yes "),
                "{calls}"
            );
        },
    );
}

#[test]
fn a_program_path_in_git_ssh_is_quoted_and_a_simple_one_gets_no_option() {
    as_owner(
        "a_program_path_in_git_ssh_is_quoted_and_a_simple_one_gets_no_option",
        |root| {
            let dir = root.join("it's my ssh");
            fs::create_dir_all(&dir).unwrap();
            let ssh = dir.join("ssh");
            fs::copy(root.join("ssh.sh"), &ssh).unwrap();
            let variables = vec![("GIT_SSH", ssh.to_str().unwrap().to_string())];
            (String::new(), variables)
        },
        |root| {
            let set = registered("team", &origin_url(root), None);
            for (variant, with_option) in [(None, true), (Some("simple"), false)] {
                if let Some(variant) = variant {
                    let config = format!("[ssh]\n\tvariant = {variant}\n");
                    fs::write(root.join("home/.gitconfig"), config).unwrap();
                }

                owner_sync(root, Prompts::Never)
                    .sync_one(&set, now())
                    .unwrap();

                let calls = fs::read_to_string(root.join("ssh.log")).unwrap();
                let fetch = calls.lines().last().unwrap();
                assert_eq!(fetch.contains("BatchMode"), with_option, "{calls}");
            }
        },
    );
}

#[test]
fn a_repository_that_needs_a_password_ends_with_the_reason_and_no_prompt() {
    as_owner(
        "a_repository_that_needs_a_password_ends_with_the_reason_and_no_prompt",
        |root| {
            // Like `ssh`: it asks on the terminal, unless it is in batch mode.
            let ssh = script(
                root,
                "asking-ssh",
                "case \" $* \" in *\" -G \"*) exit 0 ;; esac\n\
                 case \"$*\" in *BatchMode=yes*) ;; *) echo ssh >> ROOT/ran ;; esac\n\
                 (: < /dev/tty) 2>/dev/null && echo terminal >> ROOT/ran\n\
                 echo 'git@git.example.com: Permission denied (publickey,password).' >&2\n\
                 exit 255\n",
            );
            let config = format!(
                "[core]\n\tsshCommand = {}\n\taskPass = {}\n\
                 [credential \"https://git.example.com\"]\n\tinteractive = true\n",
                ssh.display(),
                trap(root, "core-askpass"),
            );
            let variables = vec![
                ("GIT_ASKPASS", trap(root, "git-askpass")),
                ("SSH_ASKPASS", trap(root, "ssh-askpass")),
                ("DISPLAY", ":0".into()),
            ];
            (config, variables)
        },
        |root| {
            let problems = owner_sync(root, Prompts::Never)
                .sync_one(&registered("team", &origin_url(root), None), now())
                .unwrap_err();
            // The same for https, without a server: git asks for a password
            // through `credential fill`.
            let https = OwnerGit::read(root, Prompts::Never).unwrap();
            let asked = credential_fill(https.command(&["credential", "fill"]));

            let problem = problems.join("\n");
            assert!(problem.contains("does not ask"), "{problem}");
            assert!(problem.contains("Permission denied"), "{problem}");
            assert!(needed_an_answer(&asked), "{asked}");
            assert_eq!(fs::read_to_string(root.join("ran")).ok(), None);

            // A manual check may ask.
            let manual = OwnerGit::read(root, Prompts::Ask).unwrap();
            credential_fill(manual.command(&["credential", "fill"]));
            let ran = fs::read_to_string(root.join("ran")).unwrap();
            assert!(ran.contains("git-askpass"), "{ran}");
        },
    );
}

/// What git says when it needs the password of `git.example.com`.
fn credential_fill(mut command: Command) -> String {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = b"protocol=https\nhost=git.example.com\n\n";
    child.stdin.take().unwrap().write_all(request).unwrap();
    let output = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn no_hook_filter_or_other_program_of_the_configuration_runs_in_a_fetch() {
    as_owner(
        "no_hook_filter_or_other_program_of_the_configuration_runs_in_a_fetch",
        |root| {
            // The set asks for the filter too.
            let work = root.join("work");
            fs::write(work.join(".gitattributes"), "* filter=trap\n").unwrap();
            git(&work, &["add", "."]);
            git(&work, &["commit", "--quiet", "-m", "filter"]);
            let bare = root.join("origin.git");
            git(&work, &["push", "--quiet", bare.to_str().unwrap(), "main"]);

            let template = root.join("template");
            let hooks = root.join("hooks");
            for dir in [&template.join("hooks"), &hooks] {
                fs::create_dir_all(dir).unwrap();
                for hook in ["reference-transaction", "post-checkout", "pre-auto-gc"] {
                    let name = dir.strip_prefix(root).unwrap().join(hook);
                    trap(root, name.to_str().unwrap());
                }
            }
            let attributes = root.join("attributes");
            fs::write(&attributes, "* filter=trap\n").unwrap();
            let config = format!(
                "[core]\n\tsshCommand = {ssh}\n\thooksPath = {hooks}\n\
                 \tfsmonitor = {monitor}\n\tattributesFile = {attributes}\n\
                 [init]\n\ttemplateDir = {template}\n\
                 [hook \"a=b\"]\n\tcommand = {hook}\n\tevent = reference-transaction\n\
                 [filter \"trap\"]\n\tsmudge = {filter}\n\tprocess = {filter}\n\trequired\n",
                ssh = root.join("ssh.sh").display(),
                hooks = hooks.display(),
                monitor = trap(root, "fsmonitor"),
                attributes = attributes.display(),
                template = template.display(),
                hook = trap(root, "configured-hook"),
                filter = trap(root, "filter"),
            );
            (config, Vec::new())
        },
        |root| {
            owner_sync(root, Prompts::Never)
                .sync_one(&registered("team", &origin_url(root), None), now())
                .unwrap();

            assert_eq!(fs::read_to_string(root.join("ran")).ok(), None);
        },
    );
}

#[test]
fn a_rewrite_of_the_owner_reaches_ssh_and_no_other_transport_and_no_redirect() {
    as_owner(
        "a_rewrite_of_the_owner_reaches_ssh_and_no_other_transport_and_no_redirect",
        |root| {
            let config = format!(
                "[core]\n\tsshCommand = {ssh}\n\
                 [url \"ssh://git@git.example.com{root}/\"]\n\
                 \tinsteadOf = https://git.example.com/\n\
                 [url \"{root}/\"]\n\tinsteadOf = https://disk.example.com/\n\
                 [url \"ext::{ext} \"]\n\tinsteadOf = https://ext.example.com/\n\
                 [protocol]\n\tallow = always\n\
                 [http \"https://git.example.com\"]\n\tfollowRedirects = true\n",
                ssh = root.join("ssh.sh").display(),
                root = root.display(),
                ext = trap(root, "transport"),
            );
            (config, Vec::new())
        },
        |root| {
            let fetch = |host: &str| {
                let target = root.join(format!("target-{host}"));
                fs::create_dir_all(&target).unwrap();
                GitSetFetcher::with_owner_access(Prompts::Never).fetch(
                    &format!("https://{host}.example.com/origin.git"),
                    None,
                    &target,
                )
            };

            assert!(fetch("git").is_ok());
            for (host, transport) in [("disk", "'file'"), ("ext", "'ext'")] {
                let error = fetch(host).unwrap_err().to_string();
                let expected = format!("transport {transport} not allowed");
                assert!(error.contains(&expected), "{host}: {error}");
            }
            assert_eq!(fs::read_to_string(root.join("ran")).ok(), None);
            let follows = OwnerGit::read(root, Prompts::Never)
                .unwrap()
                .command(&[
                    "config",
                    "--get-urlmatch",
                    "http.followRedirects",
                    "https://git.example.com/team/catalog.git",
                ])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&follows.stdout).trim(), "false");
        },
    );
}
