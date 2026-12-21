//! The merge that puts a confirmed request live.
//!
//! When the requester confirms the result, the request waits in `releasing`
//! and a merge is queued (`merges`). This server, never the AI or a runner,
//! merges the request's pull request with its own token
//! (`AX_GITHUB_MERGE_TOKEN`), and the repository's CI deploys what was merged.
//! The merge names the commit the developer tested and approved
//! (`release.approvedSha`), so GitHub refuses it if anything was pushed since.
//! It ends in the system event `released` (the merge commit and when) or
//! `releaseFailed`, whose note says why and hands the request back to the
//! developer.
//!
//! A failure worth retrying (GitHub unreachable, rate-limited or failing) is
//! tried again up to [`MAX_ATTEMPTS`] times; anything else fails at once.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::config::GitHubMerge;
use crate::lang::Lang;
use crate::notifications;
use crate::projects::Project;
use crate::requests::lifecycle::{Event, Status};
use crate::requests::store::{self, Actor, StoredRequest, field};
use crate::runner::git::Repo;

/// Tries before a merge that keeps failing for a passing reason gives up.
pub const MAX_ATTEMPTS: i32 = 3;
/// How long a worker holds a merge: far longer than the calls take. A merge
/// whose worker died comes back when the lease runs out, as another attempt.
pub const LEASE: Duration = Duration::from_secs(5 * 60);
/// One GitHub call.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Queues the merge a request needs on reaching `status` (`releasing`),
/// unless one is already open. `lang` is the confirmer's.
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
    if status != Status::Releasing {
        return Ok(());
    }
    sqlx::query(
        "insert into merges (request_id, lang) values ($1, $2)
         on conflict (request_id) where status in ('queued', 'running') do nothing",
    )
    .bind(request)
    .bind(lang.pick("ko", "en"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A claimed merge.
#[derive(Debug, Clone, Copy)]
struct Job {
    id: i64,
    request: i64,
    lang: Lang,
    /// Including this one.
    attempts: i32,
}

/// What a merge came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Merged now, or already merged; the merge commit when GitHub names one.
    Merged { commit: Option<String> },
    /// Not merged, for a reason a person has to act on, in the confirmer's language.
    Refused(String),
    /// Not merged for now: worth another try.
    Retry(String),
}

/// Merges pull requests on GitHub with the server's merge token.
#[derive(Debug, Clone)]
pub struct Merger {
    pub http: reqwest::Client,
    /// GitHub's REST API, without a trailing slash (`AX_GITHUB_API`).
    pub api: String,
    pub settings: GitHubMerge,
}

impl Merger {
    /// Merges the pull request of `request`'s work run into the project's branch.
    pub async fn merge(&self, request: &StoredRequest, project: Option<&Project>, lang: Lang) -> Outcome {
        let refused = |ko: &str, en: &str| Outcome::Refused(lang.pick(ko, en).to_owned());
        let work = field(&request.details, "work");
        let (Some(number), Some(approved)) = (
            work["mergeRequest"]["number"].as_u64(),
            field(&request.details, "release")["approvedSha"].as_str().filter(|s| is_sha(s)),
        ) else {
            return refused("병합할 풀 리퀘스트가 없습니다.", "There is no pull request to merge.");
        };
        let Some(project) = project else {
            return refused("요청의 프로젝트를 찾을 수 없습니다.", "The request's project was not found.");
        };
        if project.repository.provider != "github" {
            return refused(
                "이 서버는 GitHub 저장소의 풀 리퀘스트만 병합합니다. 담당 개발자가 직접 병합해 주세요.",
                "This server merges pull requests on GitHub only. The developer merges it by hand.",
            );
        }
        let Some(token) = &self.settings.token else {
            return refused(
                "병합 토큰(AX_GITHUB_MERGE_TOKEN)이 설정되지 않아 병합하지 않았습니다. 운영자에게 알려 주세요.",
                "No merge token (AX_GITHUB_MERGE_TOKEN) is set, so it was not merged. Tell the operator.",
            );
        };
        let Some(repo) = Repo::parse(&project.repository.url) else {
            return refused("저장소 주소를 읽을 수 없습니다.", "The repository URL cannot be read.");
        };
        let url = format!("{}/repos/{}/{}/pulls/{number}", self.api, repo.owner, repo.name);

        let pr = match self.call(self.http.get(&url), token.expose()).await {
            Ok(pr) => pr,
            Err(Call::Retry(why)) => return Outcome::Retry(why),
            Err(Call::Refused(status, message)) => return refusal(lang, status, &message),
        };
        if pr["merged"].as_bool() == Some(true) {
            // Merged already (by a person, or by an earlier attempt whose answer was lost).
            return Outcome::Merged {
                commit: pr["merge_commit_sha"].as_str().filter(|s| is_sha(s)).map(str::to_owned),
            };
        }
        if pr["state"].as_str() != Some("open") {
            return refused(
                "풀 리퀘스트가 닫혀 있어 병합하지 않았습니다.",
                "The pull request is closed, so it was not merged.",
            );
        }
        if pr["head"]["sha"].as_str() != Some(approved) {
            return moved(lang);
        }
        let body = json!({ "sha": approved, "merge_method": self.settings.method });
        match self.call(self.http.put(format!("{url}/merge")).json(&body), token.expose()).await {
            Ok(merged) => Outcome::Merged { commit: merged["sha"].as_str().filter(|s| is_sha(s)).map(str::to_owned) },
            // The head is not the commit named.
            Err(Call::Refused(409, _)) => moved(lang),
            Err(Call::Refused(status, message)) => refusal(lang, status, &message),
            Err(Call::Retry(why)) => Outcome::Retry(why),
        }
    }

    async fn call(&self, request: reqwest::RequestBuilder, token: &str) -> Result<Value, Call> {
        let response = request
            .timeout(TIMEOUT)
            .bearer_auth(token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "ax-request-portal")
            .send()
            .await
            .map_err(|e| Call::Retry(format!("GitHub unreachable: {e}")))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let message = body["message"].as_str().unwrap_or_default().to_owned();
        if status.as_u16() == 429 || status.is_server_error() {
            return Err(Call::Retry(format!("GitHub {status}: {message}")));
        }
        Err(Call::Refused(status.as_u16(), message))
    }
}

enum Call {
    Retry(String),
    Refused(u16, String),
}

/// The mock's `mergeRefusal(lang, 'moved')`.
fn moved(lang: Lang) -> Outcome {
    Outcome::Refused(
        lang.pick(
            "승인한 뒤 풀 리퀘스트에 새 커밋이 올라와 병합하지 않았습니다. 다시 테스트해 주세요.",
            "The pull request got new commits after the approval, so it was not merged. Test it again.",
        )
        .to_owned(),
    )
}

/// Why GitHub would not merge, with its own words when it gave any.
fn refusal(lang: Lang, status: u16, message: &str) -> Outcome {
    let why = match status {
        401 | 403 | 404 => lang.pick(
            "병합 토큰으로 이 풀 리퀘스트를 병합할 수 없습니다.",
            "The merge token cannot merge this pull request.",
        ),
        // 405: not mergeable (conflicts, required checks or reviews missing).
        _ => lang.pick("GitHub이 병합을 거절했습니다.", "GitHub refused the merge."),
    };
    let message = message.trim();
    Outcome::Refused(if message.is_empty() { why.to_owned() } else { format!("{why} ({message})") })
}

/// A git commit id, as the contract's `Release` holds them.
fn is_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn claim(db: &PgPool) -> Result<Option<Job>, sqlx::Error> {
    let row = sqlx::query(
        "update merges
            set status = 'running', started_at = now(), attempts = attempts + 1,
                lease_until = now() + make_interval(secs => $1)
          where id = (select id from merges
                       where (status = 'queued' and run_after <= now())
                          or (status = 'running' and lease_until < now())
                       order by run_after, id for update skip locked limit 1)
          returning id, request_id, lang, attempts",
    )
    .bind(LEASE.as_secs_f64())
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let lang: String = row.try_get("lang")?;
    Ok(Some(Job {
        id: row.try_get("id")?,
        request: row.try_get("request_id")?,
        lang: if lang == "en" { Lang::En } else { Lang::Ko },
        attempts: row.try_get("attempts")?,
    }))
}

async fn finish(db: impl sqlx::PgExecutor<'_>, job: i64, status: &str, error: Option<&str>) -> Result<(), sqlx::Error> {
    sqlx::query("update merges set status = $2, error = $3, finished_at = now(), lease_until = null where id = $1")
        .bind(job)
        .bind(status)
        .bind(error)
        .execute(db)
        .await?;
    Ok(())
}

/// Runs one due merge, if there is one. Returns whether there was.
///
/// # Errors
///
/// Database failures (GitHub's are recorded on the merge instead).
pub async fn run_once(db: &PgPool, merger: &Merger) -> Result<bool, sqlx::Error> {
    let Some(job) = claim(db).await? else { return Ok(false) };
    let request = {
        let mut conn = db.acquire().await?;
        StoredRequest::find(&mut conn, job.request).await?
    };
    let Some(request) = request.filter(|r| r.status == Status::Releasing) else {
        // Moved on without the merge: nothing to do.
        finish(db, job.id, "done", None).await?;
        return Ok(true);
    };
    let project = Project::find(db, &request.project_id.to_string()).await?;
    let outcome = match merger.merge(&request, project.as_ref(), job.lang).await {
        Outcome::Retry(why) if job.attempts < MAX_ATTEMPTS => {
            tracing::warn!(merge = job.id, request = job.request, %why, "merge will be tried again");
            sqlx::query(
                "update merges set status = 'queued', error = $2, lease_until = null,
                        run_after = now() + make_interval(secs => $3)
                  where id = $1",
            )
            .bind(job.id)
            .bind(&why)
            .bind(f64::from(job.attempts * 30))
            .execute(db)
            .await?;
            return Ok(true);
        }
        Outcome::Retry(why) => {
            tracing::warn!(merge = job.id, request = job.request, %why, "merge given up");
            Outcome::Refused(
                job.lang
                    .pick(
                        "GitHub에 연결하지 못해 병합하지 않았습니다. 잠시 뒤 다시 확인을 요청해 주세요.",
                        "GitHub could not be reached, so it was not merged. Ask for the confirmation again later.",
                    )
                    .to_owned(),
            )
        }
        other => other,
    };
    apply(db, job, &outcome).await?;
    Ok(true)
}

/// Ends the merge: the request goes `released` or `releaseFailed`, if it
/// still waits for it.
async fn apply(db: &PgPool, job: Job, outcome: &Outcome) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    let Some(mut request) =
        StoredRequest::find_for_update(&mut tx, job.request).await?.filter(|r| r.status == Status::Releasing)
    else {
        finish(&mut *tx, job.id, "done", None).await?;
        tx.commit().await?;
        return Ok(());
    };
    let at = store::now_iso(&mut *tx).await?;
    let (event, note, failed) = match outcome {
        Outcome::Merged { commit } => {
            let mut release =
                request.details.get("release").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
            release["releasedAt"] = json!(at);
            if let Some(commit) = commit {
                release["commit"] = json!(commit);
            }
            request.details.insert("release".into(), release);
            (Event::Released, None, None)
        }
        Outcome::Refused(why) | Outcome::Retry(why) => (Event::ReleaseFailed, Some(why.as_str()), Some(why.as_str())),
    };
    let from = request.status;
    request.status = event.rule().to;
    store::add_event(&mut tx, request.id, Actor::System, event.as_str(), Some(from), Some(request.status), note)
        .await?;
    request.save(&mut tx).await?;
    let owners = store::owners_of(&mut *tx, request.project_id).await?;
    notifications::notify_status(&mut tx, &request, &owners, event.as_str(), None).await?;
    finish(&mut *tx, job.id, if failed.is_some() { "failed" } else { "done" }, failed).await?;
    tx.commit().await?;
    Ok(())
}

/// Runs every due merge; for tests and one-off runs. Returns how many ran.
///
/// # Errors
///
/// Database failures.
pub async fn run_pending(db: &PgPool, merger: &Merger) -> Result<usize, sqlx::Error> {
    let mut ran = 0;
    while run_once(db, merger).await? {
        ran += 1;
    }
    Ok(ran)
}

/// The background worker: runs merges as they become due, checking every two
/// seconds. It runs whatever takes the AI's jobs (this server or a runner).
pub fn spawn(db: PgPool, merger: Merger) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match run_once(&db, &merger).await {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(Duration::from_secs(2)).await,
                Err(error) => {
                    tracing::warn!(%error, "merge worker");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_ids() {
        assert!(is_sha("abc1234"));
        assert!(is_sha(&"f".repeat(40)));
        assert!(!is_sha("abc12"));
        assert!(!is_sha("ABC1234"));
        assert!(!is_sha("abc123z"));
    }

    #[test]
    fn refusals_say_why_in_the_confirmers_language() {
        assert_eq!(
            refusal(Lang::En, 405, "Pull Request is not mergeable"),
            Outcome::Refused("GitHub refused the merge. (Pull Request is not mergeable)".into())
        );
        assert_eq!(
            refusal(Lang::Ko, 403, " "),
            Outcome::Refused("병합 토큰으로 이 풀 리퀘스트를 병합할 수 없습니다.".into())
        );
        assert_eq!(
            moved(Lang::En),
            Outcome::Refused(
                "The pull request got new commits after the approval, so it was not merged. Test it again.".into()
            )
        );
    }
}
