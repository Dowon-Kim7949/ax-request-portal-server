---
title: LLM-WIKI Change Log
tags:
  - llm-wiki
  - needs-review
status: needs_review
doc_type: change_log
project: ax-request-portal-server
last_updated: 2026-12-11
author: cli-generated
last_edited_by: claude-code
wiki_block_version: v1
source_files:
  - Cargo.toml
evidence:

related:
  - docs/llm-wiki/index.md
visibility: public
contains_sensitive_info: false
---

# LLM-WIKI Change Log

This is an append-only change log. Do not edit existing entries; add new changes at the top.

## 2026-12-21 - The runner waits for the pull request's CI

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/ci.rs (new), runner/github.rs (`checks`), runner/mod.rs (the wait in the work run), config.rs (`AX_RUNNER_CI_TIMEOUT`)
  - tests: crates/api/tests/runner.rs (fake GitHub reports CI), unit tests in runner/ci.rs and config.rs
  - deploy/.env.example, deploy/compose.yaml, README.md, README.ko.md (the setting, the token's Checks and Commit statuses read; README.ko's `AX_SCOPE_CHECK` default and who merges)
  - docs/llm-wiki: domains/11_runner, OPERATIONS, SECURITY
- summary:
  - After opening or reusing the pull request, a work run waits for the check runs and commit statuses on its head, preview deployment included, before handing over. A failing check makes it `tests_failed`; what CI said leads the summary. No CI within two minutes, a wait past `AX_RUNNER_CI_TIMEOUT`, or checks GitHub will not show hand the run over with the agent's outcome and a note.
  - No contract change: the run waits in `opening_mr`, and the result is in `outcome` and `summary`.
  - Runner settings in OPERATIONS and Runner are cited by line range again (`config.rs#L283-L387`, `compose.yaml#L81-L103`); the old ranges had drifted. SECURITY now names all three GitHub tokens.
- evidence:
  - crates/api/src/runner/ci.rs, crates/api/src/runner/github.rs#symbol:checks, crates/api/tests/runner.rs
- caveats:
  - Tested against a fake GitHub only; not yet run against a real repository's CI.
- review items:
  - domains/11_runner, OPERATIONS, SECURITY are needs_review.

## 2026-12-21 - Three human steps; the server merges what the requester confirms

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - contract/ (pinned to the frontend's f8787d1), deploy/compose.yaml (`FRONTEND_REF`, `AX_SCOPE_CHECK` default, `AX_GITHUB_MERGE_TOKEN`, `AX_MERGE_METHOD`), deploy/.env.example
  - crates/api/src/requests/ (`lifecycle`: `releasing`, `approveWork`, `released`, `releaseFailed`, `SELF_CONFIRM`, turn `system`; `transitions`, `commands`, `actions`, `errors`, `handlers`), crates/api/src/releases.rs (new: the merge queue and worker), crates/api/migrations/20261221000000_releasing.sql
  - crates/api/src/ai/jobs.rs, ai/agent.rs (test checklist reset, preview from the project, `headSha` kept), runner/github.rs, runner/mod.rs (`headSha`, the pull request's body), projects/ (`repository.previewUrl`), notifications/mod.rs, dashboard.rs (`dueSoon`, wanted-by dates), config.rs, main.rs, implemented.rs, routes.rs (`sendPreviewFeedback`, `updateRelease` gone: 45 operations)
  - tests: crates/api/tests/releases.rs (new), transitions.rs, dashboard.rs, runner.rs, ai.rs
  - README.md, CLAUDE.md (the merge rule)
  - docs/llm-wiki: domains/05_lifecycle (rewritten), 00_overview, 03_projects, 07_notifications, 08_dashboard_releases, 09_ai_jobs, 11_runner, 12_platform, ARCHITECTURE_CONVENTIONS, DATA_MODEL, DOMAIN_FEATURES, GLOSSARY, OPERATIONS, SECURITY
  - docs/llm-wiki: domains/04_requests, API_CONTRACTS (status only)
- summary:
  - The port follows the frontend's lifecycle: the developer approves the work, tests every criterion on the pull request's preview and approves (`approveWork`, pinning `release.approvedSha`), and the requester confirms (`confirmResult` → `releasing`). On a developer's own request the approval confirms it in the same transaction.
  - A worker in the server merges the pull request of a `releasing` request with its own token (`AX_GITHUB_MERGE_TOKEN`), naming the approved commit, and applies `released` or `releaseFailed` with the reason. It is apart from the AI's jobs, so a runner never merges.
  - A run's preview comes from the project's `repository.previewUrl`; the release date, the requester's preview feedback and the requester's checklist are gone. The scope check is off by default.
- evidence:
  - crates/api/src/requests/lifecycle.rs, crates/api/src/releases.rs, crates/api/tests/releases.rs, crates/api/tests/transitions.rs
- caveats:
  - The merge has run only against a fake GitHub in the tests.
  - The runner does not wait for the repository's CI before the developer tests; the preview may not be deployed yet when the run ends.

## 2026-12-11 - One record of the real runs

- status: needs_review
- actor: claude-code
- scope: docs
- changed:
  - docs/llm-wiki/domains/09_ai_jobs.md, docs/llm-wiki/domains/11_runner.md: the open questions no longer say a work run has not run against real GitHub and Claude; they record the 2026-11-24 ~ 26 runs from a local Compose stack (reports, a work run that pushed its branch and opened a pull request, later runs on the same pull request) and that a non-default project branch has run only in the tests
  - docs/llm-wiki/project-profile.md: the real runs (from a local Compose stack) and the deployment to an internal test host are told apart
- evidence:
  - crates/api/tests/runner.rs (`a_project_branch_is_read_worked_from_and_receives_the_pull_request`); the runs' pull request and usage ledger belong to the deployment that made them, outside this repository
- caveats:
  - The edited documents are back to needs_review.
  - The 2026-11-23 entry saying nothing had run against the real Claude API or GitHub stays as written; this log is append-only.

## 2026-11-27 - A project's branch: stored, listed, cloned

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - contract/ (frontend 3273b55): `ProjectRepository.branch`, `listRepositoryBranches`; 47 operations
  - crates/api/migrations/20261127000000_project_branch.sql (`projects.repository_branch`)
  - crates/api/src/projects/mod.rs, projects/handlers.rs (`branch_name`, `repository.branch`), projects/branches.rs (`listRepositoryBranches`), error.rs (`repository_not_found`), implemented.rs, routes.rs
  - crates/api/src/config.rs (`GitHubRead`: `AX_GITHUB_READ_TOKEN`, `AX_GITHUB_API`), state.rs, main.rs; deploy/compose.yaml, deploy/.env.example, README.md
  - crates/api/src/runner/mod.rs (`clone --branch`), runner/git.rs (a missing branch is not retried)
  - docs/llm-wiki: domains/03_projects, domains/11_runner, domains/12_platform, DATA_MODEL, DOMAIN_FEATURES, OPERATIONS, SECURITY
  - docs/llm-wiki: API_CONTRACTS, ARCHITECTURE_CONVENTIONS (status only)
- summary:
  - A project may name the branch the AI works from; the report and the work run clone it, and the pull request goes into it. Without one, the repository's default branch, as before.
  - `listRepositoryBranches` reads GitHub with a read-only token of the server's own; anything it cannot read is one `404 repositoryNotFound`, and the form takes a typed name.
  - The status-only documents cite a changed source file; nothing they say changed, so they only go back to `needs_review` for a re-approval.
- evidence:
  - crates/api/tests/projects.rs (`a_project_names_the_branch_the_ai_works_from`), crates/api/tests/branches.rs, crates/api/tests/runner.rs (`a_project_branch_is_read_worked_from_and_receives_the_pull_request`), unit tests `branch_names_follow_git`, `github_reading`, `a_refused_token_is_not_tried_again`
- caveats:
  - Without `AX_GITHUB_READ_TOKEN` no branch list is read; a deployment adds the token to `deploy/.env`.
  - GitLab repositories get no branch list (the runner handles GitHub only).

## 2026-11-26 - Deployed; backup and restore written down

- status: needs_review
- actor: claude-code
- scope: docs
- changed:
  - docs/llm-wiki/OPERATIONS.md: a Backup and restore section (database dump, uploads archive, `.env` copy; restore order); `scripts/smoke.sh` is for throwaway stacks, since its data cannot be deleted
  - docs/llm-wiki/project-profile.md: the open question about deployment and real runs is answered
- evidence:
  - deploy/compose.yaml (the `db` service and the `uploads` volume); the commands were run on a deployment, and a dump was restored into a scratch database
- caveats:
  - The edited documents are back to needs_review.
  - No backup schedule is part of this repository.

## 2026-11-26 - Compose's published ports are settings

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - deploy/compose.yaml, deploy/.env.example: the web's and the API's host ports come from `AX_WEB_PORT` (default 8088) and `AX_API_PORT` (default 8080, still on 127.0.0.1 only)
  - README.md, README.ko.md: the Compose-only settings, ports included
  - docs/llm-wiki: OPERATIONS, domains/11_runner (the runner service's line range moved)
- evidence:
  - deploy/compose.yaml
- caveats:
  - The edited documents are back to needs_review.
  - Ports are read by Compose only; the server's own `AX_BIND` is unchanged.

## 2026-11-26 - A run that changed nothing is judged by the open pull request

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/mod.rs: a work run with no changed file keeps the open pull request's link and is `success` when tests ran and pass, `tests_failed` when they fail, `error` otherwise or without an open pull request (`Unchanged`)
  - crates/api/src/runner/github.rs: `open_pull_request` looks the pull request up without opening one
  - docs/llm-wiki: domains/11_runner
- evidence:
  - crates/api/tests/runner.rs (`a_runner_reports_with_evidence_then_opens_a_pull_request`), crates/api/src/runner/mod.rs (`a_run_that_changed_nothing_is_judged_by_the_open_pull_request`)
- caveats:
  - The edited document is back to needs_review.
  - The contract's outcomes are unchanged; a check-only success reads like any other success, told apart by its summary.

## 2026-11-26 - A work run installs dependencies before it tests

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/agent.rs: the work prompt has the agent install dependencies first with the project's lockfile, restore tracked files the install changes, fix the cause when tests cannot run, and answer `error` when they still cannot
  - docs/llm-wiki: domains/11_runner
- evidence:
  - crates/api/src/runner/agent.rs (`a_work_run_installs_before_it_tests`)
- caveats:
  - The edited document is back to needs_review.
  - This is an instruction to the agent; whether the tests really ran is still read from its answer.

## 2026-11-26 - A work run is held to the scope the requester confirmed

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/agent.rs: the request brief carries the confirmed scope in words (`confirmed_scope`) instead of the decision's ids; the work prompt says the confirmed scope wins over the plan and open questions
  - docs/llm-wiki: domains/11_runner
- evidence:
  - crates/api/src/runner/agent.rs (`the_confirmed_scope_reaches_the_agent_in_words`), crates/api/tests/runner.rs (`a_runner_reports_with_evidence_then_opens_a_pull_request`)
- caveats:
  - The edited document is back to needs_review.
  - Staying within the scope is asked of the agent, not enforced; the developer still reviews the pull request.

## 2026-11-26 - A refused token costs nothing; a work run shows its whole cost

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/mod.rs: a work run checks with `git push --dry-run` that the token may push before the agent runs
  - crates/api/src/runner/git.rs: a refused token (401, 403, 404, failed sign-in, no write access) fails without retry (`refused`); git runs with `LC_ALL=C`
  - crates/api/src/ai/jobs.rs, crates/api/src/ai/usage.rs: `work.costKrw` is every attempt's cost since the run started (`spent_since`), not the last attempt's
  - docs/llm-wiki: domains/09_ai_jobs, 10_ai_settings_budget, 11_runner, SECURITY
- evidence:
  - crates/api/tests/runner.rs (`a_token_that_cannot_push_ends_the_work_before_the_agent_runs`), crates/api/tests/ai.rs (`a_failing_job_is_retried_then_given_up`), crates/api/src/runner/git.rs (`a_refused_token_is_not_tried_again`)
- caveats:
  - The edited documents are back to needs_review.
  - Recognising a refusal reads git's English error text; a message not in the list still retries.

## 2026-11-26 - Wiki trust counts only pages about the software

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/runner/mod.rs: a report's wiki evidence leaves out the wiki's own navigation and bookkeeping pages (`navigation_page`, by `doc_type` or standard path); `front_matter` also reads `doc_type`
  - crates/api/src/runner/agent.rs: the report prompt asks for pages about the software, not the index, README, profiles, log, templates or guides
  - docs/llm-wiki: domains/09_ai_jobs, 11_runner, GLOSSARY
- evidence:
  - crates/api/tests/runner.rs (`a_runner_reports_with_evidence_then_opens_a_pull_request`), crates/api/src/runner/mod.rs (`navigation_pages_are_no_evidence`)
- caveats:
  - The edited documents are back to needs_review.
  - The trust thresholds themselves (the frontend's `deriveWikiTrust`) are unchanged.

## 2026-11-26 - The usage ledger books how a call actually ran

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/ai/mod.rs, crates/api/src/ai/usage.rs: `Spend` and `Call` carry the call's `runtime`; `book` stores it instead of deriving it from the task
  - crates/api/src/ai/settings.rs: `agent_runtime(provider)`; `runtime_for` keeps the frontend's per-task default
  - crates/api/src/ai/runner.rs: a runner's spend is booked as the provider's coding agent for every task, a report included (it was booked as `api`)
  - crates/api/src/ai/claude.rs, crates/api/src/ai/jobs.rs, crates/api/src/requests/handlers.rs: the server's own calls are booked as `api`
  - docs/llm-wiki: domains/04_requests, 09_ai_jobs, 10_ai_settings_budget, 11_runner, SECURITY
- evidence:
  - crates/api/tests/runner.rs (`a_runner_reports_with_evidence_then_opens_a_pull_request`), crates/api/src/ai/settings.rs (unit tests)
- caveats:
  - The edited documents are back to needs_review. SECURITY only cites `runner.rs`; its statements still hold.
  - Rows booked before this change keep runtime `api` for runner reports; the ledger is never rewritten.

## 2026-11-23 - Open questions from the first write-up resolved

- status: needs_review
- actor: claude-code
- scope: code, docs
- changed:
  - crates/api/src/ai/jobs.rs: in-process jobs now hold a lease (`WORKER_LEASE`); a result applies only while the claim is live; jobs claimed past `MAX_ATTEMPTS` are given up
  - crates/api/src/requests/store.rs, crates/api/src/dashboard.rs: `store::may_open` is the one read rule behind `can_read` and the schedule's `canOpen`
  - README.md, README.ko.md, deploy/.env.example, crates/api/src/config.rs: stale sentences about `login` responses and work runs corrected
  - docs/llm-wiki: domains/00_overview, 04_requests, 08_dashboard_releases, 09_ai_jobs, 11_runner, API_CONTRACTS, OPERATIONS
- evidence:
  - crates/api/tests/ai.rs (`a_job_another_server_holds_waits_for_its_lease`, `a_job_its_workers_keep_dying_on_is_given_up`)
- caveats:
  - The edited documents are back to needs_review.

## 2026-11-23 - Wiki written from the code

- status: needs_review
- actor: claude-code
- scope: docs
- changed:
  - docs/llm-wiki/ (every document), domains renumbered 01-12 in dependency order (auth to platform)
  - CLAUDE.md (adapter block, wiki command, CI line)
  - .github/workflows/llm-wiki.yml (new; CLI pinned to llm-wiki-governance@1.42.0)
  - llm-wiki.config.json (type backend, mode standard, impact.source_changed error)
- summary:
  - Replaced every placeholder with source-backed content: 12 domain documents, overview, features, architecture conventions, API contracts, data model, operations, security, glossary, backend profile.
  - Hub files (`Cargo.toml`, `config.rs`, `error.rs`, `main.rs`, `state.rs`, `deploy/compose.yaml`, workflows) are cited by line range or section only, so unrelated edits do not trip `impact.source_changed` once documents are verified.
- evidence:
  - crates/api/src (per-domain `#symbol:` citations), crates/api/migrations, crates/api/tests
- caveats:
  - Nothing has run against the real Claude API or GitHub yet; the AI and runner documents describe tested behaviour against local fakes.
  - `README.md` ("Sign-in") says the contract lists only 200 and 400 for `login`; the pinned contract also declares 401 (noted in API_CONTRACTS.md).
  - `deploy/.env.example` says work runs wait for a coding agent either way; with a runner token the runner does them (noted in domains/11_runner.md).
- review items:
  - Every document is needs_review; a person approves each with `npx llm-wiki-governance@1.42.0 review --approve <path>`.
  - Two code observations recorded as open questions: `dashboard::releases` repeats the read rule of `StoredRequest::can_read` instead of calling it (domains/08); the in-process worker resets every unclaimed running job on start, so it assumes one instance per database (domains/09).
  - The statements were checked against the code by a second pass; its corrections are included.

## 2026-11-23 - LLM-WIKI initial documents created

- status: needs_review
- actor: llm-wiki-cli
- scope: docs
- changed:
  - docs/llm-wiki/
- summary:
  - Created the initial LLM-WIKI document structure with `llm-wiki init --write`.
- evidence:
  - Cargo.toml
- caveats:
  - This is a CLI-generated draft and requires human review.

