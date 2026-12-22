//! The owner routes of the shared catalog sets and a qualified repository
//! id in a path, sent in process through the daemon's router.

use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::Router;
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::ServerStatePaths;
use narsor_engine::registry::{
    BranchListError, BranchLister, ListingAccess, RepositoryEntry, RepositoryRegistry,
};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::api::ApiServices;
use crate::auth_gate::OwnerAuth;
use crate::catalog_sets::test_support::{
    commit, now, team_sets, Answer, FakeFetcher, Scratch, URL,
};
use crate::catalog_sets::CatalogSets;
use crate::controller_protocol::test_support::NoLaunches;

const TOKEN: &str = "owner-token";

/// Records the remotes it is asked about and the access; answers `main`.
#[derive(Default)]
struct Branches(Mutex<Vec<(String, ListingAccess)>>);

impl BranchLister for Branches {
    fn list_branches(
        &self,
        remote: &str,
        access: &ListingAccess,
    ) -> Result<Vec<String>, BranchListError> {
        self.0
            .lock()
            .unwrap()
            .push((remote.to_string(), access.clone()));
        Ok(vec!["main".to_string()])
    }
}

fn router(scratch: &Scratch, sets: &Arc<CatalogSets>, branches: Arc<Branches>) -> Router {
    let control = ProtocolService::new(
        ControlPlane::new(ServerStatePaths::new(scratch.0.join("state"))),
        Arc::new(NoLaunches {
            catalog: scratch.catalog(),
        }),
    );
    super::super::router(
        OwnerAuth::Trusted {
            token: TOKEN.to_string(),
        },
        scratch.catalog(),
        ApiServices {
            control: Some(Arc::new(control)),
            catalog_sets: Some(Arc::clone(sets)),
            branch_lister: Some(branches),
            ..ApiServices::default()
        },
    )
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = request
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn only_the_owner_lists_and_updates_sets_and_a_refused_update_requests_nothing() {
    let scratch = Scratch::new();
    let sets = team_sets(&scratch, FakeFetcher::serving(&commit('a')));
    let router = router(&scratch, &sets, Arc::default());

    for (method, uri) in [
        ("GET", "/control/v1/catalog-sets"),
        ("POST", "/control/v1/catalog-sets/update"),
        ("POST", "/control/v1/catalog-sets/check"),
        ("POST", "/control/v1/catalog-sets/forget-host-key"),
    ] {
        for token in [None, Some("wrong")] {
            let (status, _) = send(&router, method, uri, token, r#"{"prefix":"team"}"#).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} {token:?}");
        }
    }
    assert!(!sets.list().sets[0].requested);
}

#[tokio::test]
async fn an_update_request_is_accepted_at_once_and_the_next_pass_fetches_the_set() {
    let scratch = Scratch::new();
    let fetcher = FakeFetcher::serving(&commit('a'));
    let sets = team_sets(&scratch, Arc::clone(&fetcher));
    sets.run_pass(now());
    let router = router(&scratch, &sets, Arc::default());

    let (status, body) = send(
        &router,
        "POST",
        "/control/v1/catalog-sets/update",
        Some(TOKEN),
        r#"{"prefix":"team"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["sets"][0]["requested"], true);

    sets.run_pass(now());
    assert_eq!(
        fetcher.calls(),
        2,
        "requested, so due before its next attempt"
    );
    assert!(!sets.list().sets[0].requested);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_applies_a_changed_registration_now_and_asks_for_no_update() {
    let scratch = Scratch::new();
    let fetcher = FakeFetcher::serving(&commit('a'));
    let sets = team_sets(&scratch, Arc::clone(&fetcher));
    let router = router(&scratch, &sets, Arc::default());
    let _loop = crate::catalog_sets::spawn_loop(Arc::clone(&sets));
    wait_for_fetches(&fetcher, 1).await;
    scratch.register(&format!(
        "sets:\n  - prefix: team\n    url: {URL}\n    ref: release\n    file: narsor-set.yaml\n"
    ));

    let (status, body) = send(
        &router,
        "POST",
        "/control/v1/catalog-sets/check",
        Some(TOKEN),
        "",
    )
    .await;

    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["sets"][0]["requested"], false, "{body}");
    wait_for_fetches(&fetcher, 2).await;
}

/// Waits until `fetcher` has run `count` fetches; the loop's own interval
/// is far longer than this wait.
async fn wait_for_fetches(fetcher: &FakeFetcher, count: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fetcher.calls() < count {
        assert!(
            std::time::Instant::now() < deadline,
            "{} fetches, not {count}",
            fetcher.calls()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_unknown_prefix_is_not_found_by_name_and_an_unknown_field_is_a_bad_request() {
    let scratch = Scratch::new();
    let sets = team_sets(&scratch, FakeFetcher::serving(&commit('a')));
    let router = router(&scratch, &sets, Arc::default());
    let update = |body: &'static str| {
        let router = router.clone();
        async move {
            send(
                &router,
                "POST",
                "/control/v1/catalog-sets/update",
                Some(TOKEN),
                body,
            )
            .await
        }
    };

    let (status, body) = update(r#"{"prefix":"nope"}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        body["message"].as_str().unwrap().contains("'nope'"),
        "{body}"
    );

    let (status, _) = update(r#"{"prefx":"team"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!sets.list().sets[0].requested);
}

#[tokio::test]
async fn the_list_shows_the_copy_and_the_last_problem_without_the_url_credentials() {
    let scratch = Scratch::new();
    let fetcher = FakeFetcher::serving(&commit('a'));
    let sets = team_sets(&scratch, Arc::clone(&fetcher));
    sets.run_pass(now());
    fetcher.answer(Answer::Fail("the host did not answer".to_string()));
    sets.run_pass(now() + chrono::Duration::days(2));
    let router = router(&scratch, &sets, Arc::default());

    let (status, body) = send(&router, "GET", "/control/v1/catalog-sets", Some(TOKEN), "").await;

    assert_eq!(status, StatusCode::OK);
    let set = &body["sets"][0];
    assert_eq!(set["commit"], commit('a'));
    assert_eq!(set["updated_at"], serde_json::to_value(now()).unwrap());
    assert!(
        set["problems"][0]
            .as_str()
            .unwrap()
            .contains("did not answer"),
        "{set}"
    );
    assert_eq!(set["url"], "https://git.example.com/team/catalog.git");
    assert!(!body.to_string().contains("s3cret"), "{body}");
}

#[tokio::test]
async fn forgetting_a_host_key_removes_only_its_lines_and_an_unknown_host_changes_nothing() {
    let scratch = Scratch::new();
    let sets = team_sets(&scratch, FakeFetcher::serving(&commit('a')));
    let router = router(&scratch, &sets, Arc::default());
    let known_hosts = scratch.0.join("status/known_hosts");
    std::fs::create_dir_all(known_hosts.parent().unwrap()).unwrap();
    std::fs::write(
        &known_hosts,
        "git.example.com ssh-ed25519 AAAA1\n\
         [git.example.com]:2222 ssh-ed25519 AAAA2\n\
         [git.example.com]:2222 ssh-rsa AAAA3\n\
         other.example.com ssh-ed25519 AAAA4\n",
    )
    .unwrap();
    let forget = |host: &'static str| {
        let router = router.clone();
        async move {
            send(
                &router,
                "POST",
                "/control/v1/catalog-sets/forget-host-key",
                Some(TOKEN),
                &serde_json::json!({ "host": host }).to_string(),
            )
            .await
        }
    };

    let (status, body) = forget("[git.example.com]:2222").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["forgotten"], true);
    assert_eq!(
        std::fs::read_to_string(&known_hosts).unwrap(),
        "git.example.com ssh-ed25519 AAAA1\nother.example.com ssh-ed25519 AAAA4\n"
    );

    let before = std::fs::read(&known_hosts).unwrap();
    let (status, body) = forget("unknown.example.com").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["forgotten"], false);
    assert_eq!(std::fs::read(&known_hosts).unwrap(), before);

    let (status, _) = forget("git.example.com ssh-rsa").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_set_entry_lists_branches_without_the_servers_own_git_setup() {
    let scratch = Scratch::new();
    let sets = team_sets(&scratch, FakeFetcher::serving(&commit('a')));
    let repository = scratch.catalog().join("sets/team/repositories");
    std::fs::create_dir_all(&repository).unwrap();
    std::fs::write(
        repository.join("api.yaml"),
        "name: API\nprovider: git\nremote: git@git.example.com:team/api.git\n",
    )
    .unwrap();
    RepositoryRegistry::new(scratch.catalog())
        .add(RepositoryEntry::new(
            "own",
            "git@git.example.com:owner/own.git",
        ))
        .unwrap();
    let branches = Arc::new(Branches::default());
    let router = router(&scratch, &sets, Arc::clone(&branches));

    for id in ["team%2Fapi", "own"] {
        let uri = format!("/control/v1/repositories/{id}/branches");
        let (status, body) = send(&router, "GET", &uri, Some(TOKEN), "").await;
        assert_eq!(status, StatusCode::OK, "{id}: {body}");
    }

    let asked = branches.0.lock().unwrap().clone();
    assert_eq!(
        asked,
        [
            (
                "git@git.example.com:team/api.git".to_string(),
                sets.listing_access()
            ),
            (
                "git@git.example.com:owner/own.git".to_string(),
                ListingAccess::User
            ),
        ],
        "the encoded qualified id reaches the listing as one id"
    );
    assert!(
        matches!(&asked[0].1, ListingAccess::Pinned { known_hosts, .. }
            if *known_hosts == scratch.0.join("status/known_hosts")),
        "{asked:?}"
    );
}
