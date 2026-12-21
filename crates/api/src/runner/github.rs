//! The GitHub calls a work run needs: its pull request, opened once and
//! reused by later runs on the same branch, or only looked up when a run
//! changed nothing; and what the repository's CI reports on the commit
//! (`ci`). The token may push, open pull requests and read checks; nothing
//! here merges, and the token should not be able to: the portal's server
//! merges, with its own token, once the requester confirms (`releases`).

use serde_json::{Value, json};

use super::RunError;
use super::ci::{self, Check};
use super::git::Repo;

pub struct GitHub<'a> {
    pub http: &'a reqwest::Client,
    pub api: &'a str,
    pub token: &'a str,
}

impl GitHub<'_> {
    async fn call(&self, request: reqwest::RequestBuilder) -> Result<Value, RunError> {
        let response = request
            .bearer_auth(self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "ax-request-portal-runner")
            .send()
            .await
            .map_err(|e| RunError::retry(format!("GitHub unreachable: {e}")))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let message = format!("GitHub {status}: {}", body["message"].as_str().unwrap_or(""));
        Err(if status.as_u16() == 429 || status.is_server_error() {
            RunError::retry(message)
        } else {
            RunError::fail(message)
        })
    }

    /// The open pull request from `branch`, or a new one into `base`; with
    /// its size, as the contract's `MergeRequestInfo`.
    pub async fn pull_request(
        &self,
        repo: &Repo,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<Value, RunError> {
        let number = match self.open_number(repo, branch).await? {
            Some(number) => number,
            None => {
                let created = self
                    .call(
                        self.http
                            .post(pulls(self.api, repo))
                            .json(&json!({ "title": title, "head": branch, "base": base, "body": body })),
                    )
                    .await?;
                created["number"].as_u64().ok_or_else(|| RunError::retry("GitHub returned no pull request number"))?
            }
        };
        self.info(repo, number).await
    }

    /// The open pull request from `branch`, if there is one, as the
    /// contract's `MergeRequestInfo`. Opens none.
    pub async fn open_pull_request(&self, repo: &Repo, branch: &str) -> Result<Option<Value>, RunError> {
        match self.open_number(repo, branch).await? {
            Some(number) => self.info(repo, number).await.map(Some),
            None => Ok(None),
        }
    }

    async fn open_number(&self, repo: &Repo, branch: &str) -> Result<Option<u64>, RunError> {
        let head = format!("{}:{branch}", repo.owner);
        let open = self.call(self.http.get(pulls(self.api, repo)).query(&[("state", "open"), ("head", &head)])).await?;
        Ok(open.as_array().and_then(|list| list.first()).and_then(|pr| pr["number"].as_u64()))
    }

    /// The pull request as the contract's `MergeRequestInfo`, with the commit
    /// at its head: the developer's approval names it, and the merge goes
    /// through only while the head is still it.
    async fn info(&self, repo: &Repo, number: u64) -> Result<Value, RunError> {
        let pr = self.call(self.http.get(format!("{}/{number}", pulls(self.api, repo)))).await?;
        let mut info = json!({
            "number": number,
            "url": pr["html_url"],
            "filesChanged": pr["changed_files"].as_u64().unwrap_or(0),
            "additions": pr["additions"].as_u64().unwrap_or(0),
            "deletions": pr["deletions"].as_u64().unwrap_or(0),
        });
        let sha = pr["head"]["sha"].as_str().filter(|s| {
            (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if let Some(sha) = sha {
            info["headSha"] = json!(sha);
        }
        Ok(info)
    }

    /// What the repository's CI reports on `sha`: its check runs, every page
    /// of them, and its commit statuses (the latest per context).
    pub async fn checks(&self, repo: &Repo, sha: &str) -> Result<Vec<Check>, RunError> {
        if !(7..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RunError::fail(format!("not a commit: {sha}")));
        }
        let commit = format!("{}/repos/{}/{}/commits/{sha}", self.api, repo.owner, repo.name);
        let mut checks = Vec::new();
        for page in 1..=10u32 {
            let page = page.to_string();
            let listed = self
                .call(self.http.get(format!("{commit}/check-runs")).query(&[("per_page", "100"), ("page", &page)]))
                .await?;
            let runs = listed["check_runs"].as_array().map(Vec::as_slice).unwrap_or_default();
            checks.extend(runs.iter().map(ci::check_run));
            let total = listed["total_count"].as_u64().and_then(|t| usize::try_from(t).ok()).unwrap_or(0);
            if runs.is_empty() || checks.len() >= total {
                break;
            }
        }
        let status = self.call(self.http.get(format!("{commit}/status")).query(&[("per_page", "100")])).await?;
        checks.extend(status["statuses"].as_array().into_iter().flatten().map(ci::commit_status));
        Ok(checks)
    }
}

fn pulls(api: &str, repo: &Repo) -> String {
    format!("{api}/repos/{}/{}/pulls", repo.owner, repo.name)
}
