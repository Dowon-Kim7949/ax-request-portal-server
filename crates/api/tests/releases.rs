//! The merge that puts a confirmed request live (`releases`), against a real
//! PostgreSQL and a GitHub that answers as told.

mod common;

use std::sync::{Arc, Mutex};

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::PgPool;

use ax_api::config::{GitHubMerge, Secret};
use ax_api::releases::{self, Merger};
use ax_api::roles::Role;
use common::*;

/// What the fake GitHub answers, and what it was asked.
#[derive(Default)]
struct Fake {
    /// The pull request's head commit.
    head: String,
    /// Already merged, with this merge commit.
    merged: Option<String>,
    /// The merge call's answer: status and body.
    merge: Option<(u16, Value)>,
    /// Bodies the merge call was sent.
    asked: Vec<Value>,
}

type Shared = Arc<Mutex<Fake>>;

async fn github(fake: Shared) -> String {
    let pull = |State(f): State<Shared>, UrlPath(n): UrlPath<u64>| async move {
        let f = f.lock().unwrap();
        Json(json!({
            "number": n, "state": if f.merged.is_some() { "closed" } else { "open" },
            "merged": f.merged.is_some(), "merge_commit_sha": f.merged, "head": { "sha": f.head },
        }))
    };
    let merge = |State(f): State<Shared>, UrlPath(_): UrlPath<u64>, Json(body): Json<Value>| async move {
        let mut f = f.lock().unwrap();
        f.asked.push(body);
        let (status, body) = f.merge.clone().unwrap_or((200, json!({ "merged": true, "sha": "feed1234cafe" })));
        (StatusCode::from_u16(status).unwrap(), Json(body))
    };
    let app = Router::new()
        .route("/repos/acme/portal/pulls/{n}", get(pull))
        .route("/repos/acme/portal/pulls/{n}/merge", put(merge))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn merger(api: &str, token: Option<&str>) -> Merger {
    Merger {
        http: reqwest::Client::new(),
        api: api.to_owned(),
        settings: GitHubMerge { token: token.map(Secret::new), method: "squash".to_owned() },
    }
}

struct World {
    dev: String,
    requester: String,
}

/// A GitHub project owned by `dev`, and request #1 filed by `requester`,
/// tested on pull request #7 at `abc1234`, approved and confirmed: `releasing`.
async fn confirmed(pool: &PgPool) -> World {
    let (_, admin) = signed_in(pool, "admin@example.com", Role::Admin).await;
    let (dev_user, dev) = signed_in(pool, "dev@example.com", Role::Developer).await;
    let (_, requester) = signed_in(pool, "req@example.com", Role::Requester).await;
    let project = json!({
        "name": "Portal", "description": "", "icon": "globe",
        "repository": { "provider": "github", "url": "https://github.com/acme/portal",
                        "previewUrl": "https://preview.example.com/pr-{pr}/" },
        "wikiPath": "docs/llm-wiki", "ownerIds": [dev_user.id.to_string()],
        "targets": [], "constraints": [], "active": true,
    });
    let (status, project) = send(pool, "POST", "/projects", Some(&admin), "en", Some(project)).await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    assert_eq!(project["repository"]["previewUrl"], "https://preview.example.com/pr-{pr}/");
    let request = json!({
        "projectId": project["id"], "type": "change", "title": "Search notices", "targetIds": [],
        "currentBehavior": "", "desiredBehavior": "Search notices by title",
        "acceptanceCriteria": [{ "text": "When I type, matching notices show" }], "attachmentIds": [],
    });
    let (status, body) = send(pool, "POST", "/requests", Some(&requester), "en", Some(request)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    sqlx::query("update requests set status = 'code_review', details = details || $1 where id = 1")
        .bind(json!({ "work": { "attempt": 1, "startedAt": "2026-11-19T00:00:00.000Z", "phase": "finished",
            "branch": "ax/request-1", "mergeRequest": { "number": 7, "url": "https://github.com/acme/portal/pull/7",
            "filesChanged": 1, "additions": 2, "deletions": 0, "headSha": "abc1234" } } }))
        .execute(pool)
        .await
        .unwrap();
    let approve = json!({ "event": "approveWork", "checks": [{ "criterionId": "c1", "result": "passed" }] });
    let (status, body) = send(pool, "POST", "/requests/1/transitions", Some(&dev), "en", Some(approve)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let confirm = json!({ "event": "confirmResult" });
    let (status, body) = send(pool, "POST", "/requests/1/transitions", Some(&requester), "ko", Some(confirm)).await;
    assert_eq!((status, &body["status"]), (StatusCode::OK, &json!("releasing")), "{body}");
    World { dev, requester }
}

async fn request(pool: &PgPool, token: &str) -> Value {
    let (status, body) = send(pool, "GET", "/requests/1", Some(token), "en", None).await;
    assert_eq!(status, StatusCode::OK);
    body
}

async fn titles(pool: &PgPool, token: &str) -> Vec<String> {
    let (_, list) = send(pool, "GET", "/notifications", Some(token), "en", None).await;
    list.as_array().unwrap().iter().map(|n| n["title"].as_str().unwrap().to_owned()).collect()
}

fn fake(head: &str) -> Shared {
    Arc::new(Mutex::new(Fake { head: head.to_owned(), ..Fake::default() }))
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_confirmation_merges_the_tested_commit(pool: PgPool) {
    let w = confirmed(&pool).await;
    let gh = fake("abc1234");
    let api = github(Arc::clone(&gh)).await;
    assert_eq!(releases::run_pending(&pool, &merger(&api, Some("ghp_merge"))).await.unwrap(), 1);

    assert_eq!(gh.lock().unwrap().asked, [json!({ "sha": "abc1234", "merge_method": "squash" })]);
    let done = request(&pool, &w.requester).await;
    assert_eq!(done["status"], "done");
    assert_eq!(
        (&done["release"]["approvedSha"], &done["release"]["commit"]),
        (&json!("abc1234"), &json!("feed1234cafe"))
    );
    assert!(done["release"]["releasedAt"].is_string());
    let last = done["timeline"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&last["event"], &last["actor"]), (&json!("released"), &json!({ "type": "system" })));
    assert!(titles(&pool, &w.requester).await.contains(&"[#1] It is live".to_owned()));
    assert!(titles(&pool, &w.dev).await.contains(&"[#1] It is live".to_owned()), "the developer hears it too");
    let open: i64 = sqlx::query_scalar("select count(*) from merges where status in ('queued', 'running')")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(open, 0);
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_pull_request_that_moved_is_not_merged(pool: PgPool) {
    let w = confirmed(&pool).await;
    let gh = fake("0ddba11");
    let api = github(Arc::clone(&gh)).await;
    releases::run_pending(&pool, &merger(&api, Some("ghp_merge"))).await.unwrap();

    assert!(gh.lock().unwrap().asked.is_empty(), "never asked to merge");
    let back = request(&pool, &w.dev).await;
    assert_eq!(back["status"], "changes_requested");
    assert!(back["release"].get("releasedAt").is_none());
    let last = back["timeline"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&last["event"], &last["actor"]), (&json!("releaseFailed"), &json!({ "type": "system" })));
    // In the language of the person who confirmed.
    assert_eq!(last["note"], "승인한 뒤 풀 리퀘스트에 새 커밋이 올라와 병합하지 않았습니다. 다시 테스트해 주세요.");
    assert!(titles(&pool, &w.dev).await.contains(&"[#1] The release failed".to_owned()));
    // The developer sends the AI back.
    let (status, body) =
        send(&pool, "POST", "/requests/1/transitions", Some(&w.dev), "en", Some(json!({ "event": "runWork" }))).await;
    assert_eq!((status, &body["status"]), (StatusCode::OK, &json!("in_progress")), "{body}");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn github_refusing_or_no_token_hands_it_back_with_the_reason(pool: PgPool) {
    let w = confirmed(&pool).await;
    // No merge token: nothing is asked of GitHub.
    releases::run_pending(&pool, &merger("http://127.0.0.1:9", None)).await.unwrap();
    let back = request(&pool, &w.dev).await;
    assert_eq!(back["status"], "changes_requested");
    let note = back["timeline"].as_array().unwrap().last().unwrap()["note"].as_str().unwrap().to_owned();
    assert!(note.contains("AX_GITHUB_MERGE_TOKEN"), "{note}");

    // Tested and confirmed again; GitHub will not merge it (a required check fails).
    sqlx::query("update requests set status = 'releasing' where id = 1").execute(&pool).await.unwrap();
    sqlx::query("insert into merges (request_id, lang) values (1, 'en')").execute(&pool).await.unwrap();
    let gh = fake("abc1234");
    gh.lock().unwrap().merge = Some((405, json!({ "message": "Required status check \"ci\" is failing." })));
    let api = github(Arc::clone(&gh)).await;
    releases::run_pending(&pool, &merger(&api, Some("ghp_merge"))).await.unwrap();
    let back = request(&pool, &w.dev).await;
    assert_eq!(back["status"], "changes_requested");
    assert_eq!(
        back["timeline"].as_array().unwrap().last().unwrap()["note"],
        "GitHub refused the merge. (Required status check \"ci\" is failing.)"
    );
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_merged_pull_request_is_live_and_a_failing_github_is_tried_again(pool: PgPool) {
    let w = confirmed(&pool).await;
    // GitHub fails: the merge waits for another try, and the request stays.
    let gh = fake("abc1234");
    gh.lock().unwrap().merge = Some((502, json!({ "message": "Bad gateway" })));
    let api = github(Arc::clone(&gh)).await;
    let m = merger(&api, Some("ghp_merge"));
    releases::run_pending(&pool, &m).await.unwrap();
    assert_eq!(request(&pool, &w.dev).await["status"], "releasing");
    let (status, attempts): (String, i32) =
        sqlx::query_as("select status, attempts from merges where request_id = 1").fetch_one(&pool).await.unwrap();
    assert_eq!((status.as_str(), attempts), ("queued", 1));

    // Meanwhile someone merged it by hand: that is the release.
    {
        let mut f = gh.lock().unwrap();
        f.merge = None;
        f.merged = Some("c0ffee1".to_owned());
    }
    sqlx::query("update merges set run_after = now() where request_id = 1").execute(&pool).await.unwrap();
    releases::run_pending(&pool, &m).await.unwrap();
    let done = request(&pool, &w.dev).await;
    assert_eq!((&done["status"], &done["release"]["commit"]), (&json!("done"), &json!("c0ffee1")));
    assert_eq!(gh.lock().unwrap().asked.len(), 1, "not asked to merge again");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_github_that_keeps_failing_is_given_up(pool: PgPool) {
    let w = confirmed(&pool).await;
    let gh = fake("abc1234");
    gh.lock().unwrap().merge = Some((503, json!({})));
    let api = github(Arc::clone(&gh)).await;
    let m = merger(&api, Some("ghp_merge"));
    for _ in 0..releases::MAX_ATTEMPTS {
        sqlx::query("update merges set run_after = now() where request_id = 1").execute(&pool).await.unwrap();
        releases::run_pending(&pool, &m).await.unwrap();
    }
    let back = request(&pool, &w.dev).await;
    assert_eq!(back["status"], "changes_requested");
    let note = back["timeline"].as_array().unwrap().last().unwrap()["note"].as_str().unwrap().to_owned();
    assert!(note.starts_with("GitHub에 연결하지 못해"), "{note}");
    let (status,): (String,) =
        sqlx::query_as("select status from merges where request_id = 1").fetch_one(&pool).await.unwrap();
    assert_eq!(status, "failed");
}
