//! The pull request's CI. After a work run pushes (or finds the pull request
//! it checked), the runner waits for what the repository's CI reports on that
//! commit, the preview deployment included: GitHub's check runs (GitHub
//! Actions and other apps) and commit statuses (outside services). Then it
//! hands the run over with the result, so the developer starts testing on a
//! preview that is there. A failing check makes the run `tests_failed`, and the
//! run's summary says what CI said.
//!
//! - A failing check ends the wait at once: the result can only stay failed.
//! - Everything passed counts once two polls in a row see the same checks, so
//!   a check another one starts (a deployment after the build) is not missed in
//!   between.
//! - Nothing reported within the grace period means the repository runs no CI
//!   for it. Still running when the wait runs out, or GitHub refusing to show
//!   the checks (a token without Checks and Commit statuses read), hands the
//!   run over all the same, saying so: the pull request is open and the run has
//!   been paid for.

use std::future::Future;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use super::RunError;

/// Where one check stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Pending,
    Passed,
    Failed,
}

/// One check run or commit status on the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub state: State,
}

/// A check run as GitHub lists it. Neutral and skipped pass, as GitHub's
/// required status checks count them; any other conclusion (failure,
/// cancelled, timed out, action required, stale) fails.
pub fn check_run(run: &Value) -> Check {
    let state = match (run["status"].as_str(), run["conclusion"].as_str()) {
        (Some("completed"), Some("success" | "neutral" | "skipped")) => State::Passed,
        (Some("completed"), _) => State::Failed,
        _ => State::Pending,
    };
    Check { name: run["name"].as_str().unwrap_or("check run").to_owned(), state }
}

/// A commit status (`success`, `pending`, `failure` or `error`).
pub fn commit_status(status: &Value) -> Check {
    let state = match status["state"].as_str() {
        Some("success") => State::Passed,
        Some("pending") => State::Pending,
        _ => State::Failed,
    };
    Check { name: status["context"].as_str().unwrap_or("status").to_owned(), state }
}

/// How long to wait for CI and how often to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// The longest wait; zero does not wait at all.
    pub timeout: Duration,
    /// How long a commit with no check at all is given before it counts as
    /// having no CI.
    pub grace: Duration,
    pub every: Duration,
}

/// What CI said about the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ci {
    /// Not asked: waiting is off, or the run has nothing to check.
    Off,
    /// Every check passed; how many there were.
    Passed(usize),
    /// The checks that failed.
    Failed(Vec<String>),
    /// No check was reported on the commit.
    Missing,
    /// Still running when the wait ran out: the checks not done yet.
    Running(Vec<String>),
    /// GitHub did not show the checks: why.
    Unread(String),
}

impl Ci {
    /// The run's outcome with CI's word on it: a failing check fails a run that
    /// delivered something; nothing else changes the agent's own outcome.
    pub fn outcome<'a>(&self, agent: &'a str) -> &'a str {
        match self {
            Self::Failed(_) if agent != "error" => "tests_failed",
            _ => agent,
        }
    }

    /// A sentence for the run's summary, in the job's language.
    pub fn note(&self, lang: &str) -> Option<String> {
        let en = lang == "en";
        Some(match self {
            Self::Off => return None,
            Self::Passed(n) if en => format!("CI: all {n} checks passed."),
            Self::Passed(n) => format!("CI 검사 {n}개가 모두 통과했습니다."),
            Self::Failed(names) if en => format!("CI failed: {}.", list(names, en)),
            Self::Failed(names) => format!("CI에서 실패한 검사: {}.", list(names, en)),
            Self::Missing if en => "No CI check was reported on this commit.".to_owned(),
            Self::Missing => "이 커밋에 보고된 CI 검사가 없습니다.".to_owned(),
            Self::Running(names) if en => format!(
                "CI had not finished when the wait ran out (still running: {}); check the pull request.",
                list(names, en)
            ),
            Self::Running(names) => format!(
                "기다리는 시간 안에 CI가 끝나지 않았습니다(진행 중: {}). 풀 리퀘스트에서 결과를 확인해 주세요.",
                list(names, en)
            ),
            Self::Unread(why) if en => format!("The CI result could not be read ({why}); check the pull request."),
            Self::Unread(why) => format!("CI 결과를 읽지 못했습니다({why}). 풀 리퀘스트에서 확인해 주세요."),
        })
    }
}

/// At most five names, then how many more.
fn list(names: &[String], en: bool) -> String {
    const SHOWN: usize = 5;
    let mut text = names.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(SHOWN);
    if more > 0 {
        text.push_str(&if en { format!(" and {more} more") } else { format!(" 외 {more}개") });
    }
    text
}

fn named(checks: &[Check], state: State) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for check in checks.iter().filter(|c| c.state == state) {
        if !names.contains(&check.name) {
            names.push(check.name.clone());
        }
    }
    names
}

/// What the polls so far add up to.
#[derive(Debug, Default)]
struct Watch {
    /// How many checks the last poll saw, all passed.
    passed: Option<usize>,
}

impl Watch {
    /// One poll's checks, `elapsed` since the wait began: the result, once
    /// there is one.
    fn see(&mut self, checks: &[Check], elapsed: Duration, timing: &Timing) -> Option<Ci> {
        let failed = named(checks, State::Failed);
        if !failed.is_empty() {
            return Some(Ci::Failed(failed));
        }
        if checks.is_empty() {
            self.passed = None;
            return (elapsed >= timing.grace).then_some(Ci::Missing);
        }
        if checks.iter().all(|c| c.state == State::Passed) {
            if self.passed == Some(checks.len()) {
                return Some(Ci::Passed(checks.len()));
            }
            self.passed = Some(checks.len());
        } else {
            self.passed = None;
        }
        None
    }
}

/// What the wait comes to when time runs out: the last checks seen, or the
/// last error when GitHub never answered.
fn ended(last: Option<&[Check]>, error: Option<String>) -> Ci {
    match last {
        Some([]) => Ci::Missing,
        Some(checks) if checks.iter().all(|c| c.state == State::Passed) => Ci::Passed(checks.len()),
        Some(checks) => Ci::Running(named(checks, State::Pending)),
        None => Ci::Unread(error.unwrap_or_else(|| "no answer".to_owned())),
    }
}

/// Polls `checks` until CI has a result or `timing.timeout` runs out. GitHub
/// being unreachable or busy is asked again; refusing is final.
pub async fn wait<F, Fut>(timing: Timing, mut checks: F) -> Ci
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Vec<Check>, RunError>>,
{
    if timing.timeout.is_zero() {
        return Ci::Off;
    }
    let start = Instant::now();
    let mut watch = Watch::default();
    let (mut last, mut error) = (None, None);
    loop {
        match checks().await {
            Ok(seen) => {
                if let Some(ci) = watch.see(&seen, start.elapsed(), &timing) {
                    return ci;
                }
                last = Some(seen);
            }
            Err(e) if !e.retry => return Ci::Unread(e.message),
            Err(e) => error = Some(e.message),
        }
        if start.elapsed() + timing.every > timing.timeout {
            return ended(last.as_deref(), error);
        }
        tokio::time::sleep(timing.every).await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::json;

    use super::*;

    fn check(name: &str, state: State) -> Check {
        Check { name: name.to_owned(), state }
    }

    const QUICK: Timing =
        Timing { timeout: Duration::from_secs(5), grace: Duration::from_millis(30), every: Duration::from_millis(5) };

    async fn polled(timing: Timing, polls: Vec<Result<Vec<Check>, RunError>>) -> (Ci, usize) {
        let mut polls: VecDeque<_> = polls.into();
        let mut asked = 0;
        let ci = wait(timing, || {
            asked += 1;
            let next = if polls.len() > 1 { polls.pop_front() } else { polls.front().cloned() };
            async move { next.unwrap_or_else(|| Ok(Vec::new())) }
        })
        .await;
        (ci, asked)
    }

    #[test]
    fn github_states_map_to_passed_pending_and_failed() {
        let run =
            |status: &str, conclusion: Value| json!({ "name": "build", "status": status, "conclusion": conclusion });
        assert_eq!(check_run(&run("completed", json!("success"))).state, State::Passed);
        assert_eq!(check_run(&run("completed", json!("skipped"))).state, State::Passed);
        assert_eq!(check_run(&run("completed", json!("neutral"))).state, State::Passed);
        for conclusion in ["failure", "cancelled", "timed_out", "action_required", "stale"] {
            assert_eq!(check_run(&run("completed", json!(conclusion))).state, State::Failed, "{conclusion}");
        }
        assert_eq!(check_run(&run("in_progress", Value::Null)).state, State::Pending);
        assert_eq!(check_run(&run("queued", Value::Null)).name, "build");
        let status = |state: &str| commit_status(&json!({ "context": "preview", "state": state })).state;
        assert_eq!(
            [status("success"), status("pending"), status("failure"), status("error")],
            [State::Passed, State::Pending, State::Failed, State::Failed]
        );
    }

    #[tokio::test]
    async fn passing_needs_two_polls_that_agree() {
        let build = check("build", State::Passed);
        let preview = |state| check("preview", state);
        let (ci, asked) = polled(
            QUICK,
            vec![
                Ok(vec![check("build", State::Pending)]),
                Ok(vec![build.clone()]),
                // The build started the preview deployment.
                Ok(vec![build.clone(), preview(State::Pending)]),
                Ok(vec![build.clone(), preview(State::Passed)]),
                Ok(vec![build.clone(), preview(State::Passed)]),
            ],
        )
        .await;
        assert_eq!((ci, asked), (Ci::Passed(2), 5));
    }

    #[tokio::test]
    async fn a_failing_check_ends_the_wait_at_once() {
        let (ci, asked) = polled(
            QUICK,
            vec![Ok(vec![check("lint", State::Failed), check("build", State::Pending), check("lint", State::Failed)])],
        )
        .await;
        assert_eq!((ci, asked), (Ci::Failed(vec!["lint".into()]), 1));
    }

    #[tokio::test]
    async fn no_check_within_the_grace_period_is_no_ci() {
        let (ci, asked) = polled(QUICK, vec![Ok(Vec::new())]).await;
        assert_eq!(ci, Ci::Missing);
        assert!(asked > 1, "the checks get time to appear");
    }

    #[tokio::test]
    async fn the_wait_ends_with_what_was_still_running() {
        let timing = Timing { timeout: Duration::from_millis(40), ..QUICK };
        let running = vec![check("build", State::Passed), check("preview", State::Pending)];
        assert_eq!(polled(timing, vec![Ok(running)]).await.0, Ci::Running(vec!["preview".into()]));
        let busy = vec![Err(RunError::retry("GitHub 502 Bad Gateway: "))];
        assert_eq!(polled(timing, busy).await.0, Ci::Unread("GitHub 502 Bad Gateway: ".into()));
    }

    #[tokio::test]
    async fn a_refusal_or_no_wait_asks_once_or_never() {
        let refused = vec![Err(RunError::fail("GitHub 403 Forbidden: Resource not accessible"))];
        assert_eq!(
            polled(QUICK, refused).await,
            (Ci::Unread("GitHub 403 Forbidden: Resource not accessible".into()), 1)
        );
        let off = Timing { timeout: Duration::ZERO, ..QUICK };
        assert_eq!(polled(off, vec![Ok(vec![check("build", State::Failed)])]).await, (Ci::Off, 0));
    }

    #[test]
    fn a_failing_check_fails_a_run_that_delivered() {
        let failed = Ci::Failed(vec!["build".into()]);
        assert_eq!(failed.outcome("success"), "tests_failed");
        assert_eq!(failed.outcome("tests_failed"), "tests_failed");
        assert_eq!(failed.outcome("error"), "error");
        for other in [Ci::Off, Ci::Passed(3), Ci::Missing, Ci::Running(vec![]), Ci::Unread("x".into())] {
            assert_eq!(other.outcome("success"), "success", "{other:?}");
        }
    }

    #[test]
    fn notes_name_the_checks() {
        let names: Vec<String> = (1..=7).map(|i| format!("c{i}")).collect();
        assert_eq!(Ci::Failed(names.clone()).note("en").unwrap(), "CI failed: c1, c2, c3, c4, c5 and 2 more.");
        assert_eq!(Ci::Failed(names).note("ko").unwrap(), "CI에서 실패한 검사: c1, c2, c3, c4, c5 외 2개.");
        assert_eq!(Ci::Passed(2).note("en").unwrap(), "CI: all 2 checks passed.");
        assert_eq!(Ci::Off.note("ko"), None);
    }
}
