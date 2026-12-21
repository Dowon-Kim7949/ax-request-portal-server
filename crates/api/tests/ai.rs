//! The AI's job queue against a real PostgreSQL: jobs queued by the
//! lifecycle, run by a provider, applied as the AI's events; the stub
//! provider, scope confirmation, retries, and requests that moved on.

mod common;

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::PgPool;

use ax_api::ai::jobs::{MAX_ATTEMPTS, run_pending};
use ax_api::ai::usage::Tokens;
use ax_api::ai::{Job, Provider, Reply, ReportResult, Spend, StubProvider, WorkResult};
use ax_api::config::AiSettings;
use ax_api::requests::store::StoredRequest;
use ax_api::roles::Role;
use common::*;

struct World {
    dev: String,
    requester: String,
}

async fn world(pool: &PgPool, lang: &str) -> World {
    let (_, admin) = signed_in(pool, "admin@example.com", Role::Admin).await;
    let (dev_user, dev) = signed_in(pool, "dev@example.com", Role::Developer).await;
    let (_, requester) = signed_in(pool, "req@example.com", Role::Requester).await;
    let project = json!({
        "name": "Portal", "description": "", "icon": "globe",
        "repository": { "provider": "gitlab", "url": "https://git.example.com/portal" },
        "wikiPath": "docs/llm-wiki", "ownerIds": [dev_user.id.to_string()],
        "targets": [], "constraints": [], "active": true,
    });
    let (_, project) = send(pool, "POST", "/projects", Some(&admin), "en", Some(project)).await;
    let request = json!({
        "projectId": project["id"], "type": "non_code", "title": "Search notices", "targetIds": [],
        "currentBehavior": "", "desiredBehavior": "Search notices by title",
        "acceptanceCriteria": [{ "text": "When I type, matching notices show" }, { "text": "When none match, a hint shows" }],
        "attachmentIds": [],
    });
    let (status, _) = send(pool, "POST", "/requests", Some(&requester), lang, Some(request)).await;
    assert_eq!(status, StatusCode::CREATED);
    World { dev, requester }
}

async fn get(pool: &PgPool, token: &str) -> Value {
    send(pool, "GET", "/requests/1", Some(token), "en", None).await.1
}

async fn jobs(pool: &PgPool) -> Vec<(String, String, i32)> {
    sqlx::query_as("select task, status, attempts from ai_jobs order by id").fetch_all(pool).await.unwrap()
}

fn settings() -> AiSettings {
    AiSettings::default()
}

async fn inbox(pool: &PgPool, token: &str) -> Vec<Value> {
    send(pool, "GET", "/notifications", Some(token), "en", None).await.1.as_array().unwrap().clone()
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn the_stub_reports_honestly_and_the_developer_reviews(pool: PgPool) {
    let w = world(&pool, "en").await;
    assert_eq!(jobs(&pool).await, [("report".into(), "queued".into(), 0)]);
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 1);
    assert_eq!(jobs(&pool).await, [("report".into(), "done".into(), 1)]);

    let request = get(&pool, &w.dev).await;
    assert_eq!(request["status"], "review");
    let report = &request["report"];
    assert_eq!(
        (&report["revision"], &report["verdict"], &report["wikiTrust"]),
        (&json!(1), &json!("undetermined"), &json!("low"))
    );
    assert!(report["summary"].as_str().unwrap().starts_with("No AI provider is connected"));
    assert_eq!(report["verification"].as_array().unwrap().len(), 2);
    assert!(report["generatedAt"].is_string());
    let last = request["timeline"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (&last["actor"], &last["event"], &last["from"], &last["to"]),
        (&json!({ "type": "ai" }), &json!("reportReady"), &json!("reporting"), &json!("review"))
    );
    assert_eq!(inbox(&pool, &w.dev).await[0]["title"], "[#1] Feasibility report is ready");
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 0, "nothing left");

    // The developer runs the work; the stub changes nothing and says so.
    let (status, _) =
        send(&pool, "POST", "/requests/1/transitions", Some(&w.dev), "ko", Some(json!({ "event": "runWork" }))).await;
    assert_eq!(status, StatusCode::OK);
    run_pending(&pool, &StubProvider, &settings()).await.unwrap();
    let request = get(&pool, &w.dev).await;
    assert_eq!(request["status"], "code_review");
    let work = &request["work"];
    assert_eq!(
        (&work["phase"], &work["outcome"], &work["attempt"], &work["branch"]),
        (&json!("finished"), &json!("error"), &json!(1), &json!("ax/request-1"))
    );
    assert!(
        work["summary"].as_str().unwrap().starts_with("AI 제공자가 연결되지 않아"),
        "in the language of whoever ran it"
    );
    assert!(work.get("mergeRequest").is_none());
    // The AI's event tells everyone concerned, the developer who ran it too.
    assert_eq!(inbox(&pool, &w.dev).await[0]["title"], "[#1] AI work is done");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn the_report_is_written_in_the_requesters_language(pool: PgPool) {
    let w = world(&pool, "ko").await;
    run_pending(&pool, &StubProvider, &settings()).await.unwrap();
    let request = get(&pool, &w.requester).await;
    assert!(request["report"]["summary"].as_str().unwrap().starts_with("AI 제공자가 연결되지 않아"));
    assert_eq!(request["report"]["verification"][0]["method"], "사람이 직접 확인");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_request_that_moved_on_is_left_alone(pool: PgPool) {
    let w = world(&pool, "en").await;
    let (status, _) =
        send(&pool, "POST", "/requests/1/transitions", Some(&w.requester), "en", Some(json!({ "event": "cancel" })))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 1);
    assert_eq!(jobs(&pool).await, [("report".into(), "done".into(), 1)]);
    let request = get(&pool, &w.requester).await;
    assert_eq!(request["status"], "cancelled");
    assert!(request.get("report").is_none());
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_job_another_server_holds_waits_for_its_lease(pool: PgPool) {
    let w = world(&pool, "en").await;
    // Another server's worker has the job, and its lease still runs.
    sqlx::query(
        "update ai_jobs set status = 'running', attempts = 1, claim = gen_random_uuid(),
                lease_until = now() + interval '10 minutes'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 0, "not taken from it");
    assert_eq!(get(&pool, &w.dev).await["status"], "reporting");

    // That server died: the lease runs out and the job is another attempt.
    sqlx::query("update ai_jobs set lease_until = now() - interval '1 second'").execute(&pool).await.unwrap();
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 1);
    assert_eq!(jobs(&pool).await, [("report".into(), "done".into(), 2)]);
    assert_eq!(get(&pool, &w.dev).await["status"], "review");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_job_its_workers_keep_dying_on_is_given_up(pool: PgPool) {
    let w = world(&pool, "en").await;
    sqlx::query(
        "update ai_jobs set status = 'running', attempts = $1, claim = gen_random_uuid(),
                lease_until = now() - interval '1 second'",
    )
    .bind(MAX_ATTEMPTS)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 1);
    assert_eq!(jobs(&pool).await, [("report".into(), "failed".into(), MAX_ATTEMPTS + 1)]);
    // Handed to the developer rather than left in `reporting`.
    assert_eq!(get(&pool, &w.dev).await["status"], "review");
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn an_answer_gets_a_new_revision(pool: PgPool) {
    let w = world(&pool, "en").await;
    run_pending(&pool, &StubProvider, &settings()).await.unwrap();
    send(
        &pool,
        "POST",
        "/requests/1/transitions",
        Some(&w.dev),
        "en",
        Some(json!({ "event": "requestInfo", "questions": ["Which list?"] })),
    )
    .await;
    let (status, _) = send(
        &pool,
        "POST",
        "/requests/1/transitions",
        Some(&w.requester),
        "en",
        Some(json!({ "event": "provideInfo", "answer": "Notices" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_pending(&pool, &StubProvider, &settings()).await.unwrap(), 1);
    let request = get(&pool, &w.dev).await;
    assert_eq!((&request["status"], &request["report"]["revision"]), (&json!("review"), &json!(2)));
}

/// A provider that finds the request feasible and asks the requester one question.
struct Feasible;

impl Provider for Feasible {
    async fn report(&self, request: &StoredRequest, job: &Job) -> Reply<ReportResult> {
        let mut stub = StubProvider.report(request, job).await.outcome.unwrap();
        stub.report["verdict"] = json!("feasible");
        stub.report["assumptions"] = json!([{ "id": "a1", "text": "Notices are server-side" }]);
        let scope = json!({ "summary": "Search box above the list", "changes": ["A search box"], "unchanged": ["The list"],
            "questions": [{ "id": "q1", "text": "Where?", "options": [{ "id": "o1", "label": "Top" }, { "id": "o2", "label": "Side" }] }] });
        Reply::ok(ReportResult { scope: Some(scope), ..stub })
    }

    async fn work(&self, request: &StoredRequest, job: &Job) -> Reply<WorkResult> {
        StubProvider.work(request, job).await
    }
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_feasible_report_asks_the_requester_first(pool: PgPool) {
    let w = world(&pool, "en").await;
    // With the scope check on (it is off by default).
    run_pending(&pool, &Feasible, &AiSettings { scope_check: true, ..settings() }).await.unwrap();
    let request = get(&pool, &w.requester).await;
    assert_eq!(request["status"], "scope_check");
    assert_eq!(request["scope"]["proposal"]["revision"], 1);
    assert_eq!(request["timeline"].as_array().unwrap().last().unwrap()["event"], "scopeReady");
    assert_eq!(inbox(&pool, &w.requester).await[0]["title"], "[#1] Please confirm the scope");

    // Without it, the same report goes straight to the developer.
    let (status, _) = send(
        &pool,
        "POST",
        "/requests/1/transitions",
        Some(&w.requester),
        "en",
        Some(json!({ "event": "reviseScope", "note": "Smaller" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    run_pending(&pool, &Feasible, &settings()).await.unwrap();
    let request = get(&pool, &w.requester).await;
    assert_eq!((&request["status"], &request["report"]["revision"]), (&json!("review"), &json!(2)));
}

/// A provider that always fails; each work attempt costs $1 (1,400 won) first.
struct Broken;

impl Provider for Broken {
    async fn report(&self, _: &StoredRequest, _: &Job) -> Reply<ReportResult> {
        Reply::retry("the model is down")
    }

    async fn work(&self, _: &StoredRequest, job: &Job) -> Reply<WorkResult> {
        let spend = Spend {
            model: job.selection.model.clone(),
            runtime: "claude_code",
            tokens: Tokens::default(),
            cost_usd: Some(1.0),
        };
        Reply::retry("the model is down").with_spend(vec![spend])
    }
}

#[sqlx::test(migrator = "ax_api::db::MIGRATOR")]
async fn a_failing_job_is_retried_then_given_up(pool: PgPool) {
    let w = world(&pool, "en").await;
    for attempt in 1..=MAX_ATTEMPTS {
        sqlx::query("update ai_jobs set run_after = now()").execute(&pool).await.unwrap();
        assert_eq!(run_pending(&pool, &Broken, &settings()).await.unwrap(), 1);
        let (_, status, attempts) = jobs(&pool).await.remove(0);
        assert_eq!(attempts, attempt);
        assert_eq!(status, if attempt < MAX_ATTEMPTS { "queued" } else { "failed" });
    }
    let error: Option<String> = sqlx::query_scalar("select error from ai_jobs").fetch_one(&pool).await.unwrap();
    assert_eq!(error.as_deref(), Some("the model is down"));
    // Given up, the AI hands the request to the developer instead of leaving
    // it in `reporting`, where nothing else could move it; nothing else runs.
    let request = get(&pool, &w.dev).await;
    assert_eq!(request["status"], "review");
    assert_eq!(request["report"]["verdict"], "undetermined");
    assert_eq!(
        request["report"]["summary"],
        "The AI could not write the report. The responsible developer reviews the request by hand."
    );
    assert_eq!(request["timeline"].as_array().unwrap().last().unwrap()["event"], "reportReady");
    let (_, status, _) = jobs(&pool).await.remove(0);
    assert_eq!(status, "failed", "the job keeps its failure for the operator");
    sqlx::query("update ai_jobs set run_after = now()").execute(&pool).await.unwrap();
    assert_eq!(run_pending(&pool, &Broken, &settings()).await.unwrap(), 0);

    // A work run that gives up goes on to code review, changing nothing.
    let (status, _) =
        send(&pool, "POST", "/requests/1/transitions", Some(&w.dev), "en", Some(json!({ "event": "runWork" }))).await;
    assert_eq!(status, StatusCode::OK);
    for _ in 1..=MAX_ATTEMPTS {
        sqlx::query("update ai_jobs set run_after = now()").execute(&pool).await.unwrap();
        run_pending(&pool, &Broken, &settings()).await.unwrap();
    }
    let request = get(&pool, &w.dev).await;
    assert_eq!(request["status"], "code_review");
    assert_eq!((&request["work"]["phase"], &request["work"]["outcome"]), (&json!("finished"), &json!("error")));
    assert_eq!(
        request["work"]["summary"],
        "The AI work run failed and changed no code. Run it again, or do the work by hand."
    );
    assert_eq!(request["work"]["costKrw"], json!(1400 * MAX_ATTEMPTS), "every attempt's cost, not the last one's");

    // The next run's cost is its own.
    let revise = json!({ "event": "requestRevision", "note": "Try again" });
    let (status, _) = send(&pool, "POST", "/requests/1/transitions", Some(&w.dev), "en", Some(revise)).await;
    assert_eq!(status, StatusCode::OK);
    for _ in 1..=MAX_ATTEMPTS {
        sqlx::query("update ai_jobs set run_after = now()").execute(&pool).await.unwrap();
        run_pending(&pool, &Broken, &settings()).await.unwrap();
    }
    let request = get(&pool, &w.dev).await;
    assert_eq!((&request["work"]["attempt"], &request["work"]["costKrw"]), (&json!(2), &json!(1400 * MAX_ATTEMPTS)));
}
