//! The AI's job queue (`ai_jobs`): queued when a request reaches `reporting`
//! or `in_progress`, claimed with `FOR UPDATE SKIP LOCKED`, run outside any
//! transaction, and applied only if the request is still where it was.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};

use uuid::Uuid;

use super::settings::{self, Selection};
use super::usage::{self, Call};
use super::{Failure, Job as JobContext, Provider, Spend};
use crate::config::AiSettings;
use crate::lang::Lang;
use crate::notifications;
use crate::projects::Project;
use crate::requests::lifecycle::{Event, Status};
use crate::requests::store::{self, Actor, StoredRequest, field};
use crate::requests::transitions::untested;

/// Tries before a job is given up; the request then waits for a person.
pub const MAX_ATTEMPTS: i32 = 3;

/// How long the in-process worker holds a job: longer than any provider call
/// (the Claude provider gives up after ten minutes). A job whose worker died
/// returns to the pool when the lease runs out, as another attempt, so
/// several servers can share one database without taking each other's jobs.
pub const WORKER_LEASE: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Report,
    Work,
}

impl Task {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Work => "work",
        }
    }

    /// The status a request waits in while the job runs.
    pub const fn waits_in(self) -> Status {
        match self {
            Self::Report => Status::Reporting,
            Self::Work => Status::InProgress,
        }
    }

    /// The job a request needs on reaching `status`, if any.
    pub const fn for_status(status: Status) -> Option<Self> {
        match status {
            Status::Reporting => Some(Self::Report),
            Status::InProgress => Some(Self::Work),
            _ => None,
        }
    }
}

/// Queues the job `request` needs in its current status, written in `lang`
/// (unless one is already open).
///
/// # Errors
///
/// Database failures.
pub async fn enqueue_for(
    tx: &mut Transaction<'_, Postgres>,
    request: i64,
    status: Status,
    lang: Lang,
) -> Result<(), sqlx::Error> {
    let Some(task) = Task::for_status(status) else { return Ok(()) };
    sqlx::query(
        "insert into ai_jobs (request_id, task, lang) values ($1, $2, $3)
         on conflict (request_id, task) where status in ('queued', 'running') do nothing",
    )
    .bind(request)
    .bind(task.as_str())
    .bind(lang.pick("ko", "en"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A claimed job.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub request: i64,
    pub task: Task,
    pub lang: Lang,
    /// Including this one.
    pub attempts: i32,
    /// A runner's claim: the token its calls must carry. `None` for the
    /// in-process worker.
    pub claim: Option<Uuid>,
}

/// Claims the next due job.
///
/// With a `lease` (the in-process worker's [`WORKER_LEASE`], a runner's
/// claim) the job carries a fresh claim token and goes back to the pool if it
/// is not finished (or, for a runner, renewed) within the lease, as another
/// attempt. Without one a job stays claimed until it ends.
///
/// # Errors
///
/// Database failures.
pub async fn claim(db: &PgPool, lease: Option<Duration>) -> Result<Option<Job>, sqlx::Error> {
    let lease = lease.map(|l| l.as_secs_f64());
    let row = sqlx::query(
        "update ai_jobs
            set status = 'running', started_at = now(), attempts = attempts + 1,
                lease_until = case when $1::float8 is null then null else now() + make_interval(secs => $1) end,
                claim = case when $1::float8 is null then null else gen_random_uuid() end
          where id = (select id from ai_jobs
                       where (status = 'queued' and run_after <= now())
                          or (status = 'running' and lease_until < now())
                       order by run_after, id for update skip locked limit 1)
          returning id, request_id, task, lang, attempts, claim",
    )
    .bind(lease)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let task: String = row.try_get("task")?;
    let lang: String = row.try_get("lang")?;
    Ok(Some(Job {
        id: row.try_get("id")?,
        request: row.try_get("request_id")?,
        task: if task == "work" { Task::Work } else { Task::Report },
        lang: if lang == "en" { Lang::En } else { Lang::Ko },
        attempts: row.try_get("attempts")?,
        claim: row.try_get("claim")?,
    }))
}

async fn finish(db: impl sqlx::PgExecutor<'_>, job: i64) -> Result<(), sqlx::Error> {
    sqlx::query("update ai_jobs set status = 'done', finished_at = now(), lease_until = null where id = $1")
        .bind(job)
        .execute(db)
        .await?;
    Ok(())
}

/// The request a claimed job is for, while it still waits for the job.
/// Otherwise (cancelled, or moved on without the AI) the job is closed and
/// `None` is returned.
///
/// # Errors
///
/// Database failures.
pub async fn request_for(db: &PgPool, job: &Job) -> Result<Option<StoredRequest>, sqlx::Error> {
    let request = {
        let mut conn = db.acquire().await?;
        StoredRequest::find(&mut conn, job.request).await?
    };
    match request.filter(|r| r.status == job.task.waits_in()) {
        Some(request) => Ok(Some(request)),
        None => {
            finish(db, job.id).await?;
            Ok(None)
        }
    }
}

/// What the job runs with: the project, the model, the language.
///
/// # Errors
///
/// Database failures.
pub async fn context(db: &PgPool, job: &Job, request: &StoredRequest) -> Result<JobContext, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let project = Project::find(&mut *conn, &request.project_id.to_string()).await?;
    let selection = match (job.task, field(&request.details, "work").get("agent")) {
        // A work run uses the agent recorded when it started.
        (Task::Work, Some(agent)) => Selection {
            provider: agent["provider"].as_str().unwrap_or("anthropic").to_owned(),
            model: agent["model"].as_str().unwrap_or_default().to_owned(),
        },
        _ => settings::selections(&mut conn).await?.resolve(&request.project_id.to_string(), job.task.as_str()).clone(),
    };
    Ok(JobContext { lang: job.lang, selection, project })
}

/// Runs one due job in this process, if there is one. Returns whether there was.
///
/// # Errors
///
/// Database failures (a provider's failure is recorded on the job instead).
pub async fn run_once<P: Provider>(db: &PgPool, provider: &P, settings: &AiSettings) -> Result<bool, sqlx::Error> {
    let Some(job) = claim(db, Some(WORKER_LEASE)).await? else { return Ok(false) };
    let Some(request) = request_for(db, &job).await? else { return Ok(true) };
    let context = context(db, &job, &request).await?;
    if job.attempts > MAX_ATTEMPTS {
        // Claimed again and again without an end: the workers keep dying on it.
        let failure = Failure { message: "the worker stopped before finishing".to_owned(), retry: false };
        complete(db, &job, &request, &context.selection, Err(failure), &[], settings).await?;
        return Ok(true);
    }
    let (outcome, spend) = match job.task {
        Task::Report => {
            let reply = provider.report(&request, &context).await;
            (reply.outcome.map(Done::Report), reply.spend)
        }
        Task::Work => {
            let reply = provider.work(&request, &context).await;
            (reply.outcome.map(Done::Work), reply.spend)
        }
    };
    if !holds(db, &job).await? {
        // The lease ran out mid-call and another attempt has the job; its
        // answer counts, not this one.
        tracing::warn!(job = job.id, request = job.request, "AI job outlived its lease");
        return Ok(true);
    }
    complete(db, &job, &request, &context.selection, outcome, &spend, settings).await?;
    Ok(true)
}

/// Whether `job`'s claim is still the live one.
async fn holds(db: &PgPool, job: &Job) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select exists (select 1 from ai_jobs where id = $1 and status = 'running' and claim = $2)")
        .bind(job.id)
        .bind(job.claim)
        .fetch_one(db)
        .await
}

/// Ends a job with what came of it: books every call, then applies the AI's
/// event if the request still waits for it. A failure worth retrying puts the
/// job back (until [`MAX_ATTEMPTS`]); any other failure gives up, and the AI's
/// turn ends with a result saying it could not do the job.
///
/// # Errors
///
/// Database failures.
pub async fn complete(
    db: &PgPool,
    job: &Job,
    request: &StoredRequest,
    selection: &Selection,
    outcome: Result<Done, Failure>,
    spend: &[Spend],
    settings: &AiSettings,
) -> Result<(), sqlx::Error> {
    let expected = job.task.waits_in();
    // Every call is booked, whatever became of it, against the person whose
    // step started the job.
    let cost_krw = book(db, job, request, selection, spend).await?;
    let (done, gave_up) = match outcome {
        Ok(done) => (done, false),
        Err(failure) => {
            let error = failure.message;
            tracing::warn!(job = job.id, request = job.request, %error, retry = failure.retry, "AI job failed");
            if failure.retry && job.attempts < MAX_ATTEMPTS {
                sqlx::query(
                    "update ai_jobs set status = 'queued', error = $2, claim = null, lease_until = null,
                            run_after = now() + make_interval(secs => $3)
                      where id = $1",
                )
                .bind(job.id)
                .bind(error)
                .bind(f64::from(job.attempts * 30))
                .execute(db)
                .await?;
                return Ok(());
            }
            sqlx::query(
                "update ai_jobs set status = 'failed', error = $2, finished_at = now(), lease_until = null
                  where id = $1",
            )
            .bind(job.id)
            .bind(error)
            .execute(db)
            .await?;
            // Given up: the AI's turn ends with a result saying so, and the
            // request goes on to the developer, who decides by hand. Without
            // this it would wait in `reporting` or `in_progress` for good:
            // only the AI's own event leads out of them.
            (given_up(job.task, request, job.lang), true)
        }
    };

    let mut tx = db.begin().await?;
    let Some(mut request) =
        StoredRequest::find_for_update(&mut tx, job.request).await?.filter(|r| r.status == expected)
    else {
        if !gave_up {
            finish(&mut *tx, job.id).await?;
        }
        tx.commit().await?;
        return Ok(());
    };
    let at = store::now_iso(&mut *tx).await?;
    let event = match done {
        Done::Report(result) => apply_report(&mut request, result, &at, settings),
        Done::Work(result) => {
            // The run's cost is every attempt's, not just this one's.
            let started = request.details["work"]["startedAt"].as_str().map(str::to_owned);
            let run_cost = match started {
                Some(since) => usage::spent_since(&mut *tx, request.id, "work", &since).await?,
                None => cost_krw,
            };
            let project = Project::find(&mut *tx, &request.project_id.to_string()).await?;
            apply_work(&mut request, result, &at, run_cost, project.as_ref())
        }
    };
    let from = request.status;
    request.status = event.rule().to;
    store::add_event(&mut tx, request.id, Actor::Ai, event.as_str(), Some(from), Some(request.status), None).await?;
    request.save(&mut tx).await?;
    let owners = store::owners_of(&mut *tx, request.project_id).await?;
    notifications::notify_status(&mut tx, &request, &owners, event.as_str(), None).await?;
    if !gave_up {
        finish(&mut *tx, job.id).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// What the AI hands over when its job gives up, in the job's language.
fn given_up(task: Task, request: &StoredRequest, lang: Lang) -> Done {
    match task {
        Task::Report => Done::Report(super::hand_over_report(
            request,
            lang,
            lang.pick(
                "AI가 보고서를 쓰지 못했습니다. 담당 개발자가 직접 검토해 주세요.",
                "The AI could not write the report. The responsible developer reviews the request by hand.",
            ),
        )),
        Task::Work => Done::Work(super::hand_over_work(lang.pick(
            "AI 작업이 실패해 코드를 바꾸지 않았습니다. 다시 실행하거나 직접 작업해 주세요.",
            "The AI work run failed and changed no code. Run it again, or do the work by hand.",
        ))),
    }
}

/// Books each spend at today's prices; returns the won booked. A model
/// without a price is logged and not booked (the frontend's `bookUsage`).
async fn book(
    db: &PgPool,
    job: &Job,
    request: &StoredRequest,
    selection: &Selection,
    spend: &[Spend],
) -> Result<f64, sqlx::Error> {
    let user = started_by(request, job.task.waits_in());
    let mut conn = db.acquire().await?;
    let mut booked = 0.0;
    for s in spend {
        let ran = Selection { provider: selection.provider.clone(), model: s.model.clone() };
        let call = Call {
            task: job.task.as_str(),
            selection: &ran,
            runtime: s.runtime,
            request_id: Some(request.id),
            user_id: user,
            tokens: s.tokens,
            cost_usd: s.cost_usd,
        };
        // The entry's business date is not used here, so any zone will do.
        match usage::book(&mut conn, "UTC", &call).await? {
            Some(entry) => booked += entry.cost_krw,
            None => tracing::warn!(model = %s.model, "AI usage of a model without a price was not booked"),
        }
    }
    Ok(booked)
}

/// The person whose step put the request where the job runs: whoever moved
/// it into `status` last; the requester when nobody did (the first report
/// starts by itself on submission). The mock API's `startedBy`.
pub fn started_by(request: &StoredRequest, status: Status) -> Uuid {
    for entry in request.timeline.iter().rev() {
        if entry["to"].as_str() != Some(status.as_str()) {
            continue;
        }
        if let Some(user) = entry["actor"]["userId"].as_str().and_then(|u| Uuid::parse_str(u).ok()) {
            return user;
        }
        break;
    }
    request.requester_id
}

/// What a job produced.
pub enum Done {
    Report(super::ReportResult),
    Work(super::WorkResult),
}

/// Stores the report (next revision) and, for a feasible or conditional one
/// with the scope check on, the scope the requester confirms.
fn apply_report(request: &mut StoredRequest, result: super::ReportResult, at: &str, settings: &AiSettings) -> Event {
    let d = &mut request.details;
    let revision = field(d, "report")["revision"].as_i64().unwrap_or(0) + 1;
    let mut report = result.report;
    report["revision"] = json!(revision);
    report["generatedAt"] = json!(at);
    let confirm = settings.scope_check && matches!(report["verdict"].as_str(), Some("feasible" | "conditional"));
    d.insert("report".into(), report);
    match result.scope.filter(|_| confirm) {
        Some(mut proposal) => {
            let scope_revision = field(d, "scope")["proposal"]["revision"].as_i64().unwrap_or(0) + 1;
            proposal["revision"] = json!(scope_revision);
            d.insert("scope".into(), json!({ "proposal": proposal }));
            Event::ScopeReady
        }
        None => Event::ReportReady,
    }
}

/// Closes the work run with the provider's result and what the whole run
/// cost, every attempt included. The developer tests the new build from the
/// start, on the pull request's preview where the project names one.
fn apply_work(
    request: &mut StoredRequest,
    result: super::WorkResult,
    at: &str,
    cost_krw: f64,
    project: Option<&Project>,
) -> Event {
    let pending = untested(request);
    let d = &mut request.details;
    let mut work = field(d, "work").clone();
    if !work.is_object() {
        work = json!({});
    }
    work["phase"] = json!("finished");
    work["finishedAt"] = json!(at);
    work["outcome"] = json!(result.outcome);
    work["summary"] = json!(result.summary);
    if cost_krw > 0.0 {
        work["costKrw"] = usage::money(usage::round_money(cost_krw));
    }
    for (key, value) in result.extra {
        work[key.as_str()] = value;
    }
    if work.get("preview").is_none() {
        let number = work["mergeRequest"]["number"].as_u64();
        let branch = work["branch"].as_str().unwrap_or_default();
        let url = number.and_then(|n| project?.repository.preview_for(n, branch));
        if let Some(url) = url {
            work["preview"] = json!({ "url": url, "screenshots": [] });
        }
    }
    d.insert("work".into(), work);
    d.insert("verification".into(), pending);
    if !result.regression.is_empty() {
        d.insert("regression".into(), Value::Array(result.regression));
    }
    Event::WorkFinished
}

/// Runs every due job; for tests and one-off runs. Returns how many ran.
///
/// # Errors
///
/// Database failures.
pub async fn run_pending<P: Provider>(db: &PgPool, provider: &P, settings: &AiSettings) -> Result<usize, sqlx::Error> {
    let mut ran = 0;
    while run_once(db, provider, settings).await? {
        ran += 1;
    }
    Ok(ran)
}

/// The background worker: runs jobs as they become due, checking every two
/// seconds. A job a stopped server left running comes back when its lease runs
/// out; only jobs claimed without one (by versions before
/// [`WORKER_LEASE`]) are put back at start, which never touches a job another
/// server holds now.
pub fn spawn<P: Provider>(db: PgPool, provider: P, settings: AiSettings) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(error) =
            sqlx::query("update ai_jobs set status = 'queued' where status = 'running' and claim is null")
                .execute(&db)
                .await
        {
            tracing::warn!(%error, "could not requeue unfinished AI jobs");
        }
        loop {
            match run_once(&db, &provider, &settings).await {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(Duration::from_secs(2)).await,
                Err(error) => {
                    tracing::warn!(%error, "AI worker");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    })
}
