---
title: Request Lifecycle
tags:
  - llm-wiki
  - verified
status: verified
doc_type: domain
project: ax-request-portal-server
last_updated: 2026-12-21
author: cli-generated
last_edited_by: claude-code
wiki_block_version: v1
source_files:
  - crates/api/src/requests/lifecycle.rs
  - crates/api/src/requests/transitions.rs
  - crates/api/src/requests/actions.rs
  - crates/api/src/requests/commands.rs
  - crates/api/src/requests/errors.rs
  - crates/api/src/releases.rs
  - contract/lifecycle.json
  - crates/api/tests/transitions.rs
  - crates/api/tests/releases.rs
evidence:
  - crates/api/src/requests/lifecycle.rs#symbol:Status
  - crates/api/src/requests/lifecycle.rs#symbol:rule
  - crates/api/src/requests/lifecycle.rs#symbol:is_user_event
  - crates/api/src/requests/lifecycle.rs#symbol:Guard
  - crates/api/src/requests/lifecycle.rs#symbol:SCOPE_REVISIONS_MAX
  - crates/api/src/requests/lifecycle.rs#symbol:SELF_CONFIRM
  - crates/api/src/requests/lifecycle.rs#symbol:the_ai_never_sends_a_persons_event
  - crates/api/src/requests/lifecycle.rs#symbol:people_act_three_times_on_the_way_to_done
  - crates/api/src/requests/transitions.rs#symbol:transition
  - crates/api/src/requests/transitions.rs#symbol:is_authorized
  - crates/api/src/requests/transitions.rs#symbol:is_responsible_developer
  - crates/api/src/requests/transitions.rs#symbol:check_guards
  - crates/api/src/requests/transitions.rs#symbol:untested
  - crates/api/src/requests/commands.rs#symbol:parse
  - crates/api/src/requests/actions.rs#symbol:save_verification
  - crates/api/src/requests/actions.rs#symbol:update_regression
  - crates/api/src/requests/actions.rs#symbol:regression_queue
  - crates/api/src/requests/errors.rs#symbol:guard_failed
  - crates/api/src/releases.rs#symbol:enqueue_for
  - crates/api/src/releases.rs#symbol:merge
  - crates/api/src/releases.rs#symbol:run_once
related:
  - docs/llm-wiki/domains/00_overview.md
  - docs/llm-wiki/domains/04_requests.md
  - docs/llm-wiki/domains/07_notifications.md
  - docs/llm-wiki/domains/09_ai_jobs.md
  - docs/llm-wiki/domains/11_runner.md
  - docs/llm-wiki/GLOSSARY.md
  - docs/llm-wiki/SECURITY.md
visibility: public
contains_sensitive_info: false
reviewed_by: Kim Dowon
reviewed_at: 2026-12-21
---

# Request Lifecycle

## Responsibility

The state machine of a request (13 statuses, 17 events, 4 guards), who may send which event, the side effects of each transition, the merge that puts a confirmed request live, and the record-keeping operations that do not change status (the developer's test checklist, regression results). The table is a port of the frontend's `src/domain/lifecycle.ts` and is tested against `contract/lifecycle.json`.

People act three times on the way to `done`: the developer approves the AI's work (`runWork`), tests every acceptance criterion on the pull request's preview and approves (`approveWork`), and the requester confirms (`confirmResult`). Nobody schedules a release: the confirmation merges the pull request, and the repository's CI deploys it.

## The table

| By | Event | From → to |
| --- | --- | --- |
| system | `startReport` | submitted → reporting |
| ai | `reportReady` | reporting → review |
| ai | `scopeReady` | reporting → scope_check (only with `AX_SCOPE_CHECK=true`) |
| ai | `workFinished` | in_progress → code_review |
| system | `released` | releasing → done |
| system | `releaseFailed` | releasing → changes_requested |
| requester | `approveScope` / `reviseScope` | scope_check → review / reporting |
| requester | `provideInfo` | info_needed → reporting |
| requester | `confirmResult` / `reportIssue` | verification → releasing / changes_requested |
| requester | `cancel` | submitted, reporting, scope_check, review, info_needed → cancelled |
| developer | `requestInfo` | review → info_needed |
| developer | `reject` | review, info_needed → rejected |
| developer | `runWork` | review, changes_requested → in_progress |
| developer | `requestRevision` / `approveWork` | code_review → in_progress / verification |

Terminal: `done`, `rejected`, `cancelled`. Whose turn (`Status::turn`): AI in `submitted`, `reporting`, `in_progress`; the system in `releasing`; requester in `scope_check`, `info_needed`, `verification`; developer in `review`, `code_review`, `changes_requested`.

## Human checkpoints

Only the 11 requester and developer events can be sent through `POST /requests/{id}/transitions` (`is_user_event`); the AI and system events are refused with `400` by the command parser. AI events are applied only by the job code after a job finishes ([AI Jobs](09_ai_jobs.md)), `released` and `releaseFailed` only by the merge worker below. So the AI can never approve the work, confirm a result or merge — the tests `the_ai_never_sends_a_persons_event` and `people_act_three_times_on_the_way_to_done` keep it that way.

**A developer's own request** (`SELF_CONFIRM`): when the developer who sends `approveWork` is the requester, `transition` applies `confirmResult` right after it, in the same transaction and with its own timeline entry, so the request goes straight to `releasing`. Only the final status notifies. `contract/lifecycle.json`'s `selfConfirm` names the pair.

## Who may send what

- Requester events: only the request's requester; an admin may also `cancel` anyone's request (`is_authorized`).
- Developer events: only a **responsible developer** — someone with `request:review` who is an admin, the assignee or a project owner (`is_responsible_developer`).
- **Check order differs from the other handlers**: body (400) → load the request (404, also when not readable) → step permission (403 `notYourStep`) → status (409 `invalid_transition`) → guards (409 `guard_failed`). There is no up-front `auth::require`, because who may act depends on the request.

## Guards

`criteriaAllPassed` (`approveWork`: every acceptance criterion `passed` on the preview, the last check of a criterion counting), `assumptionsUnchecked` (`runWork` from review: every report assumption checked), `scopeUnanswered` (`approveScope`: every scope question answered with a valid option), `scopeRevisionsUsed` (`reviseScope` at most `SCOPE_REVISIONS_MAX` = 2, counted from the timeline). `reportIssue` needs a note (1–2000 characters), a body rule (`400`), not a guard. Also a `409 guard_failed`: `runWork`, `requestRevision` and `reviseScope` stop when the request has reached its AI cost limit; `provideInfo` never does, so a requester is never stuck ([AI Settings and Budget](10_ai_settings_budget.md)).

## Side effects

Everything happens under a row lock (`find_for_update`) in one transaction: status and `details` update, a timeline row (`Actor::User`, with the command's note), notifications for the new status ([Notifications](07_notifications.md)), a job for `reporting` or `in_progress` ([AI Jobs](09_ai_jobs.md)), and a merge for `releasing` (`releases::enqueue_for`).

- `runWork` / `requestRevision` create a new `work` record (`attempt + 1`, phase `queued`, branch `ax/request-{id}`) and snapshot the work agent (`provider`, `model`, `runtime`) from the AI settings; the job uses that snapshot even if settings change. A request without an assignee is assigned to the developer who started work.
- `workFinished` (in the job code) resets the test checklist (`verification`) to every criterion pending (`untested`): each build is tested again.
- `approveWork` stores the checks as `verification` and pins the pull request's head (`work.mergeRequest.headSha`, recorded by the runner) as `release.approvedSha`; without a recorded head `release` is empty and the merge will refuse.
- `approveScope` stores the decision, `requestInfo` the question, `reject` the reason; `reportIssue`'s note is the timeline note.

## The release

When a request reaches `releasing`, a merge is queued in `merges` (one open per request; `lang` is the confirmer's, for the failure note). The table is apart from `ai_jobs`, so a runner never takes a merge and nothing is booked as AI usage. A worker in the server (`releases::spawn`, started in `main` whenever there is a database, whatever takes the AI's jobs) claims due merges with `FOR UPDATE SKIP LOCKED` and a 5-minute lease, and `Merger::merge`:

1. refuses without a pull request number and an `approvedSha`, for a project that is not on GitHub, without `AX_GITHUB_MERGE_TOKEN`, or with a repository URL that names no `owner/name`;
2. reads the pull request (`GET /repos/{owner}/{repo}/pulls/{n}`): already merged counts as released (its `merge_commit_sha`); closed is refused; a head other than `approvedSha` is refused with the mock's "new commits after the approval" note;
3. merges (`PUT …/merge` with `sha: approvedSha` and `merge_method` from `AX_MERGE_METHOD`, `squash` by default). A `409` (the head moved) is the same refusal; any other refusal carries GitHub's own message.

Unreachable, `429` and `5xx` answers are retried, 30 and 60 seconds later; the third failure gives up with a note saying GitHub could not be reached. The outcome is applied in one transaction, only if the request is still `releasing`: `released` sets `release.releasedAt` and `release.commit`, `releaseFailed` keeps the reason as the timeline note (`Actor::System`) and hands the request back to the developer, whose next step is `runWork`.

## Record-keeping operations

| Operation | Endpoint | Who | Rules |
| --- | --- | --- | --- |
| `saveVerification` | `PUT /requests/{id}/verification` | responsible developer | only in `code_review` (409 `notTesting`; 403 `developerOnlyTest`); no timeline, no notification |
| `updateRegression` | `PUT /requests/{id}/regression` | responsible developer | not on closed requests (409); unknown check ids are ignored |
| `regressionQueue` | `GET /regression-checks` | `regression:view` | open requests with regression checks, by request id; responsible ones only, admins all |

## Evidence

- `crates/api/src/requests/lifecycle.rs#symbol:Status`, `crates/api/src/requests/lifecycle.rs#symbol:rule`, `crates/api/src/requests/lifecycle.rs#symbol:is_user_event`, `crates/api/src/requests/lifecycle.rs#symbol:Guard`, `crates/api/src/requests/lifecycle.rs#symbol:SCOPE_REVISIONS_MAX`, `crates/api/src/requests/lifecycle.rs#symbol:SELF_CONFIRM` — the table; its `mod tests` reads `contract/lifecycle.json` through `ax_contract::lifecycle()`.
- `crates/api/src/requests/lifecycle.rs#symbol:the_ai_never_sends_a_persons_event`, `crates/api/src/requests/lifecycle.rs#symbol:people_act_three_times_on_the_way_to_done` — the checkpoint guarantees.
- `crates/api/src/requests/transitions.rs#symbol:transition`, `crates/api/src/requests/transitions.rs#symbol:is_authorized`, `crates/api/src/requests/transitions.rs#symbol:is_responsible_developer`, `crates/api/src/requests/transitions.rs#symbol:check_guards`, `crates/api/src/requests/transitions.rs#symbol:untested` — order, permission, guards, effects, the chained confirmation.
- `crates/api/src/requests/commands.rs#symbol:parse` — per-event body fields.
- `crates/api/src/requests/actions.rs#symbol:save_verification`, `crates/api/src/requests/actions.rs#symbol:update_regression`, `crates/api/src/requests/actions.rs#symbol:regression_queue` — record-keeping.
- `crates/api/src/requests/errors.rs#symbol:guard_failed` — the mock's messages.
- `crates/api/src/releases.rs#symbol:enqueue_for`, `crates/api/src/releases.rs#symbol:merge`, `crates/api/src/releases.rs#symbol:run_once` — the merge.
- Tests: `crates/api/tests/transitions.rs` (`from_review_to_release`, `a_developers_own_request_goes_live_on_their_approval`, `questions_answers_and_rejection`, `scope_answers_and_rewrites`, `who_may_cancel_and_what_is_refused`, `regression_checks`); `crates/api/tests/releases.rs` (the merge against a fake GitHub: success, a moved head, no token, GitHub refusing, retries, a pull request merged by hand).

## Open Questions

- When the frontend changes `lifecycle.json`, the unit tests fail until this port follows; the change has to start in the frontend ([API Contracts](../API_CONTRACTS.md)).
- A pull request behind its base branch is merged as GitHub allows; with branch protection requiring an up-to-date branch GitHub refuses it, and the request goes back to the developer. Updating the branch automatically would change the head the developer tested, so it is not done.
- The worker does not wait for the repository's CI after merging; `done` means merged, and the deployment is the CI's.

## Review Notes

- Keep this document as `needs_review` until it has been reviewed.
- Once reviewed, approve it with `llm-wiki review --approve <path>`. An agent does not approve its own edits.
