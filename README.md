# AX Request Portal — Server

[![CI](https://github.com/Dowon-Kim7949/ax-request-portal-server/actions/workflows/ci.yml/badge.svg)](https://github.com/Dowon-Kim7949/ax-request-portal-server/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**English** · [한국어](README.ko.md)

The reference backend for **[AX Request Portal](https://github.com/Dowon-Kim7949/ax-request-portal)**, an AI-assisted work request portal. Written in Rust (axum, PostgreSQL).

The two repositories meet at one contract. The frontend owns it: `src/api/contract.ts` generates `docs/openapi.json`, the frontend's mock API and its typed client. This server copies that document byte for byte from a pinned frontend commit and implements it. Neither side imports the other's code.

> **Status: every contract operation is implemented (45 of 45)** against PostgreSQL: sign-in, people and teams, projects, requests and their lifecycle (up to merging the pull request a requester confirms), attachments, saved drafts, notifications, the dashboard and the release schedule, and the operator's AI budget, model settings, prices and usage report. The AI's two jobs run either in the server (Claude writes the report from the request alone, or a stub says no provider is connected) or, with a runner, as Claude Code on a clone of the project's GitHub repository: a report backed by its code and wiki, and work that ends in a pull request.

## How the contract stays in step

| Piece | What it does |
| --- | --- |
| `contract/openapi.json` | The frontend's contract at the commit in `contract/SOURCE`. Never edited here. |
| `contract/lifecycle.json` | The frontend's request lifecycle as data (statuses, transitions, who sends each event, guards by event, the confirmation a developer's own request chains, turns and stages), from the same commit. The server's port (`requests::lifecycle`) is tested against it. |
| `scripts/sync-contract.sh <ref>` | Copies both documents from a frontend branch, tag or commit and pins the demo's frontend build to the same commit. |
| CI `contract` job | Fails if the copy differs from the pinned commit. |
| Tests | Every operation in the contract answers (`501` until implemented); the server's error codes and roles equal the contract's `ApiError.code` and `Role`. |

Changing the API therefore starts in the frontend repository: change `contract.ts`, merge, then run `scripts/sync-contract.sh main` here and implement.

## Run it

You need Docker. Nothing else has to be installed.

```bash
# Whole stack: PostgreSQL + API + the frontend built against this API
docker compose -f deploy/compose.yaml up --build
# open http://localhost:8088  (API: http://localhost:8080/healthz)
bash scripts/smoke.sh        # end-to-end check of the running stack, sign-in included
```

There are no built-in accounts. Create the first admin with the server's CLI; it prompts for the password (at least 12 characters):

```bash
docker compose -f deploy/compose.yaml exec ax-backend \
  ax-api user create --email you@example.com --name "Your Name" --role admin
```

Develop with cargo inside the pinned toolchain image (`rust:1.100`), or with a local `rustup` that reads `rust-toolchain.toml`:

```bash
bash scripts/cargo.sh test --workspace
bash scripts/cargo.sh clippy --workspace --all-targets -- -D warnings
bash scripts/cargo.sh fmt --all
```

The database tests need PostgreSQL: `scripts/cargo.sh test` starts a throwaway one (container `ax-server-test-db`, in memory) and CI runs one as a service. With a local `rustup`, set `DATABASE_URL` to a server where the user may create databases; each test gets a fresh one.

## Sign-in

- `POST /auth/login` returns an opaque bearer token (`axs_` and 256 random bits). The server stores only its SHA-256, in `sessions`.
- A sign-in ends after `AX_SESSION_IDLE` unused (default 24 hours) and `AX_SESSION_MAX` after signing in (default 7 days). There is no refresh; on `401` the frontend asks the person to sign in again.
- `logout` ends the session at once, and deactivating an account ends all of its sign-ins on their next request.
- Passwords are hashed with Argon2id (19 MiB, 2 passes). A failed sign-in answers the same way whatever the reason (no such account, deactivated, wrong password), and takes as long.
- Guessing is limited per email: past `AX_LOGIN_ATTEMPTS` (5) failed sign-ins within `AX_LOGIN_LOCKOUT` (15 minutes), sign-ins for that email answer `401` with when to try again, even with the right password, until the lockout has passed. Attempts are counted before the password is checked, so parallel guesses cannot slip past, and unknown emails are counted alike, so nothing tells which emails exist. A successful sign-in clears the count. Someone who knows an email can keep it locked by guessing; an admin can still send that person a setup link.
- Errors match the frontend's mock API: `401 unauthorized` for a failed sign-in or a missing, unknown or ended token; `403 forbidden` for a role without the permission; `400 bad_request` with `issues` for a body that does not match the contract. Messages follow `Accept-Language`.
- Roles and permissions are the frontend's `src/domain/roles.ts` (5 roles, 13 permissions). Operator accounts are provisioned by the service, never by an admin: only the CLI makes them.

| Command | What it does |
| --- | --- |
| `ax-api` / `ax-api serve` | Applies pending migrations, then serves |
| `ax-api migrate` | Applies pending migrations and exits |
| `ax-api user create --email E --name N --role R` | Creates an active account; the only way to make an operator |
| `ax-api user set-password --email E` | Sets or resets a password and ends that account's sessions |

Passwords are never command-line arguments: the CLI prompts for them, or reads the first line of standard input with `--password-stdin`.

## People and teams

- Anyone signed in can list people, including deactivated ones, and teams. Adding or changing either needs `user:manage` (admins).
- The rules are the mock API's:
  - Emails are unique ignoring case (`400`).
  - Team names are unique ignoring case and 1–40 characters after trimming (`400`).
  - An unknown person or team is `404`.
  - Admins cannot change their own role or deactivate themselves (`400`).
  - Nobody creates or changes an operator through the API (`403`).
- Nothing is deleted. A deactivated person's sessions end at once. A renamed team keeps everything that points at it, because records refer to teams by id.
- Checks run in the mock API's order: session (`401`), body (`400`, listing every problem in `issues`), permission (`403`), then the operation's rules.
- People added through the API have no password yet. An admin makes a one-time **setup link** for them (`POST /users/{id}/setup-link`, `201 { token, expiresAt }`); the frontend shows it as `/setup#token=…`, and the person sets a password there (`POST /auth/setup`, public), which signs them in.
  - A link works once and for `AX_SETUP_LINK_TTL` (72 hours). Only the newest link of a person works, so making a new one is how a forgotten password is reset; using it ends the person's other sessions.
  - Not for operators (`403`, use `ax-api user set-password`) or deactivated people (`400`); deactivating someone deletes their unused link. An unknown, used or expired link is `401`, like a failed sign-in.
  - The token is stored as its SHA-256 only, like a session's, and rides in the URL fragment, which never reaches a server log.

## Requests

- `createRequest` (`request:create`) files a request: it starts `submitted` and moves to `reporting` at once (`startReport`), where the AI writes the feasibility report. It goes to the project's first owner. An unknown or inactive project, a target the project does not have, or an attachment that is not the caller's is `400`.
- The precheck advice (`precheckRequest`, and stored with every new request) is a rule port of the frontend's `precheck.ts`: vague words, criteria not written as "when X, Y happens", missing reproduction steps, past dates. It never blocks, and speaks the request's language. With Claude connected (`AX_AI_PROVIDER=anthropic`), `precheckRequest` also asks the precheck model (Haiku by default, effort `low`) and adds its advice for fields the rules said nothing about, booked against the caller; a failure or an answer slower than 20 seconds leaves the rules alone. The answer's `aiAdvice` says which happened (`included`, `failed`, or `notConnected` when no model was asked), and the wizard says when only the rules checked the draft. Advice stored with a new request stays rule-based.
- Who may open a request: whoever filed it, anyone with `request:read:all`, and its responsible developers (the assignee and the project's owners). Anyone else gets the same `404` as for a request that does not exist.
- `listRequests` takes `scope` (`mine`, `assigned` with `request:review`, `all` with `request:read:all`), a comma-separated `status`, `projectId` and `q` (title, or `#id`), most recently changed first.
- People act three times: the developer approves the AI's work (`runWork`), tests every acceptance criterion on the pull request's preview and approves it (`approveWork`), and the requester confirms the result (`confirmResult`), which leaves the request `releasing` until this server merges it. On a developer's own request the approval confirms it too, in the same call. The optional scope check (`AX_SCOPE_CHECK`, off by default) adds the requester's confirmation of the AI's reading before the developer.
- `transitionRequest` takes the eleven events a person may send. It checks, in the mock API's order: the body, whether the person may open the request (`404`), whether the step is theirs (`403 notYourStep`, before anything about the status: the requester sends a requester's event, an admin may also cancel, a responsible developer sends a developer's), the status (`409 invalid_transition`), then the guards (`409 guard_failed`: every criterion passed on the preview, assumptions confirmed, scope questions answered, at most two scope rewrites). The AI's and the system's events are never accepted from the API, so the AI cannot step past a person.
- The change, its timeline entry, the job it needs and the notifications it sends are one transaction, on the request's locked row. Besides moving a request, a responsible developer saves the test checklist while testing the preview and records regression results. `approveWork` pins the pull request's head commit (`release.approvedSha`).
- Notifications are kept as a message key and parameters, and written out in the reader's language when listed (the mock's texts, word for word). The person who caused one is not told; settings can turn in-app notifications off or keep only those that ask for action; each person keeps at most 200. Only in-app notifications are sent; e-mail and messenger settings are stored for a backend that sends those.
- **The AI's jobs.** Reaching `reporting` queues a report, reaching `in_progress` a work run (`ai_jobs`). A background worker claims due jobs (`FOR UPDATE SKIP LOCKED`, so several instances never run one twice), calls the provider outside any transaction, and applies the result as the AI's own event (`reportReady`, or `scopeReady` when a feasible or conditional report needs the requester's confirmation; `workFinished`), only if the request is still where it was. A failing job is retried twice, 30 and 60 seconds later (a failure that would only repeat, such as a refusal, is not retried). A job that gives up still ends the AI's turn: its event carries a result saying the AI could not do it (an `undetermined` report, or a work run with `outcome: error`), so the request reaches the developer instead of waiting where only the AI could move it. The cause stays on the job (`ai_jobs.error`). The AI never sends a person's event: it cannot approve the work, confirm a result, skip a review, or move a request past a human checkpoint.
- With `AX_AI_PROVIDER=stub` (the default) the provider says, in the language of whoever queued the job, that no AI provider is connected, assesses nothing (`undetermined`) and changes no code (`outcome: error`), so the lifecycle can be used end to end while a developer decides by hand.
- **Claude** (`AX_AI_PROVIDER=anthropic`) writes the report with one Messages API call (`POST /v1/messages`, over HTTP: there is no official Rust SDK), with the model the AI settings choose for the project (Opus by default), effort `high`, structured output (`output_config.format`), the instructions cached, and server-side fallback on a safety decline where the model takes it (not Haiku).
  - It reads the request and its project's description, screens and rules, not the code or the wiki. So it claims nothing it did not read: as in the frontend's mock, a report without evidence is `undetermined` (a `non_code` request is `out_of_scope`), its plan is empty and its wiki trust `low`. What Claude adds is for the developer who decides: how each criterion would be checked, what to ask the requester, what to confirm in the code, which project rules the request could break, which other screens to re-check, a size and the risks. The server keeps criteria and rules in the request's and project's order and drops screens the project does not have.
  - Every call is booked in `ai_usage` against the person whose step started the job (the requester for the first report), even when the job fails. A refusal, a rejected request (`4xx`) or running out of tokens fails the job at once; an outage or a rate limit is retried.
  - Work runs need the runner (below); without it, a run says so and changes nothing.
- **The runner** (`ax-api runner`, the `ax-runner` service, `--profile runner`) runs both jobs as Claude Code (`claude -p`, `--bare`, a JSON schema for the answer, capped by the request's remaining AI budget) on a fresh clone of the project's GitHub repository, at the project's branch (`repository.branch`; the repository's default branch when it names none). With `AX_RUNNER_TOKEN` set the server runs no AI jobs itself; the runner takes them over three routes outside the contract (`/runner/claim`, `/runner/jobs/{id}/heartbeat`, `/runner/jobs/{id}/result`), with that token and a per-job claim. A claim lasts 10 minutes and is renewed while the agent works; a silent runner's job goes back to the pool as another attempt, and a late answer under an old claim is refused. The runner has no database access, and the agent never holds the git token.
  - **Report**: the agent reads the code and the wiki (no edits, no shell). The runner keeps the wiki pages and files that exist and reads each page's review state from its front matter. The server decides what the report may claim, under the frontend's rules: no wiki evidence is `undetermined`, wiki trust comes from the pages' review state (all reviewed `high`, at least half `medium`, else `low`), and open questions, low trust or a rule conflict make it at most `conditional`. A `feasible` or `conditional` report carries the scope proposal the requester confirms.
  - **Work**: the run's branch `ax/request-<id>`, grown from the project's branch (later runs continue it), the agent edits and runs the tests in the clone (no network tools), the runner commits, pushes and opens the pull request into the project's branch, or reuses the open one. A branch the repository does not have fails the run without retries. Its size, its head commit, the test counts and the wiki pages it edited go to the run (`mergeRequest` with `headSha`, `tests`, `wikiChanges` with `pendingReview`), a pending regression check is added per screen the report said to re-check, and the run's preview is the project's `repository.previewUrl` with the pull request filled in. The runner then waits for the repository's CI on the pull request's head (check runs and commit statuses, the preview deployment included; `AX_RUNNER_CI_TIMEOUT`) and only then hands the run to the developer: a failing check makes it `tests_failed`, and its summary says what CI reported. The runner never merges, and its token should not be able to. A wiki page the agent edited is never left `status: verified`; the runner sets it back to `needs_review`.
  - Claude Code's own cost estimate (`total_cost_usd`, per model when it reports one) is booked against the person whose step started the job.
- **The release.** When the requester confirms, a merge is queued (`merges`, apart from the AI's jobs, so a runner never takes one). A worker in the server, whatever takes the AI's jobs, merges the pull request on GitHub with its own token (`AX_GITHUB_MERGE_TOKEN`), naming the approved commit, so GitHub refuses it if anything was pushed since; the repository's CI deploys what was merged. It ends in the system event `released` (the merge commit and when, in `release`) or `releaseFailed`, whose note says why (the head moved, GitHub refused, no token, not a GitHub repository) and which hands the request back to the developer. GitHub unreachable or failing is tried again twice; a pull request someone already merged counts as released.
- **Dashboard and schedule.** `dashboard` (`dashboard:view`) counts what was filed and went live in a month (this month by default, compared with the same days of the month before while it runs), the average lead time, open and late work (past the wanted-by date), the open requests wanted within the week and what needs attention; `releases` (`schedule:view`) is the company-wide schedule, each request on the day it went live or, while open, on the day it is wanted by, and says per request whether the viewer may open it. Every day and month is on the business calendar (`AX_TIME_ZONE`). The AI cost fields are the month's booked AI spending against the monthly limit.
- Requests keep what lists filter on in columns and the rest of the contract's `WorkRequest` as one JSONB object; the timeline is its own append-only table. Numbers start at 1.
- **Attachments.** `uploadAttachment` (`request:create`) takes the multipart field `file`, up to 10 MB (`400` without a file or above the limit, checked before the permission as in the mock API), and keeps it in `AX_UPLOAD_DIR` under a random id. Only the uploader may put it on a request; a request keeps each attachment once, in the order given.
  - The contract has no download operation, and an `<img>` cannot send the bearer token. So `Attachment.url` is a signed link to `GET /files/{id}`, the one route outside the contract: an HMAC of the id and an expiry, made afresh whenever the server shows the attachment, valid for 12 to 24 hours. An altered or expired link is `404`. The key is made on first start and kept in the database (`server_secrets`), so there is no secret to configure.
  - Only the types the frontend opens in place (PNG, JPEG, GIF, WebP, AVIF, BMP, PDF) are served as themselves; anything else, SVG and HTML included, is served as `application/octet-stream` to download, always with `nosniff`.
- **Saved drafts** (`request:create`) are half-written requests a person keeps to finish later, on any device. Each is private to its writer: anyone else's id is `404`.
  - The content is the contract's `DraftContent`, kept as sent in one JSONB column: every field optional, only abuse ceilings checked (10,000 characters, 50 items). Its attachments must be the writer's own uploads (`400` per index, `content.attachmentIds.<i>`).
  - A create repeated with the same `clientId` answers with the draft the first one made, as it is now. One person keeps at most `AX_DRAFTS_PER_ACCOUNT` (20); one more is `409 limit_reached`. The account row is locked meanwhile, so two saves cannot both take the last place.
  - An update sends the version it started from: a draft saved since is `409 conflict`. Check and write happen on the locked row.
  - Filing a request with `draftId` deletes that draft in the same transaction.

## AI settings, budget and usage

These are the service operator's (`operator`, made only with the CLI): `budget:manage`, `agent:manage` and `usage:view`.

- **Provider keys come only from the configuration**: `AX_ANTHROPIC_API_KEY`, or one key per task (`AX_ANTHROPIC_API_KEY_PRECHECK`, `_REPORT`, `_WORK`) so each task's spending shows on its own key in the provider's console. `getAiSettings` shows a provider as connected with the last four characters of its keys, once Claude is in use (`AX_AI_PROVIDER=anthropic`, or a runner with `AX_RUNNER_TOKEN`); with the stub a key is shown as not connected, since nothing uses it. `setProviderKey` and `removeProviderKey` answer `403`, as creating an operator through the API does. Only Anthropic can be connected; OpenAI stays in the contract and is never connected here.
- **Model per task** (`getAiSettings`, `updateAiSettings`): a default for `precheck`, `report` and `work`, and per-project overrides. Every selection must be a connected provider's model with a price (`400`); an unknown project or one task named twice for a project is `400`. A work run records the agent and model it uses (`work.agent`).
- **Prices** (`getAiPricing`, `updateAiPricing`): USD per million tokens (input, cache read, cache write, output) and the exchange rate. A model still in use cannot be removed (`409`). New prices apply to usage booked from then on; booked usage keeps its price.
- **Budget** (`getBudget`, `updateBudget`): a monthly limit, a per-request limit (not above a set monthly limit) and an alert threshold, in whole won; `0` is no limit, which is where a new server starts. As in the mock API, the monthly limit is shown, not enforced. The per-request limit is: once a request's booked AI cost reaches it, `runWork`, `requestRevision` and `reviseScope` are `409 guard_failed` until an operator raises it. Answering a developer's question is never refused.
- **Usage** (`aiUsage`, `?month=YYYY-MM`): one ledger row per model call or agent run (`ai_usage`), priced when booked, against the person whose action started it and the team they were in at that moment. The report adds it up by provider, model, task, day, request (top ten), team and person, the same way the mock API does. Requests show their own usage to whoever may read the full report (`report:read`).
- Settings live in `ai_config`, one JSON document each; a missing one is the template's default (`src/config/ai.ts`: Haiku for precheck, Opus for report and work, and its price table with a placeholder exchange rate). Writes hold one advisory lock, so removing a price cannot race choosing that model.

## Configuration

With Compose, put settings in `deploy/.env`: copy [`deploy/.env.example`](deploy/.env.example), which explains each one. Git ignores `.env` files, and so does the Docker build context. Compose alone also reads `POSTGRES_PASSWORD`, `FRONTEND_REF` and the published host ports, `AX_WEB_PORT` (default `8088`, open to the network) and `AX_API_PORT` (default `8080`, on `127.0.0.1` only); `scripts/smoke.sh` takes the matching `WEB=` and `API=` URLs.

| Variable | Default | Meaning |
| --- | --- | --- |
| `AX_BIND` | `0.0.0.0:8080` | Listen address |
| `AX_BASE_PATH` | `/` | Where the contract is mounted. The frontend's nginx strips `/api/` before proxying, so `/` is right behind it; use `/api` if your proxy keeps the prefix. |
| `DATABASE_URL` | unset | PostgreSQL URL. Unset runs without a database (`/readyz` says `not_configured`; sign-in answers `500`). |
| `AX_SESSION_IDLE` | `24h` | A sign-in ends after this long unused (`s`, `m`, `h` or `d`) |
| `AX_SESSION_MAX` | `7d` | A sign-in ends this long after signing in, however much it is used |
| `AX_SETUP_LINK_TTL` | `72h` | How long a one-time setup link works |
| `AX_LOGIN_ATTEMPTS` | `5` | Failed sign-ins per email before sign-ins for it are refused |
| `AX_LOGIN_LOCKOUT` | `15m` | The window failed sign-ins are counted in, and how long the refusal lasts |
| `AX_ANTHROPIC_API_KEY` | unset | Claude Platform key for every AI task. Never returned by the API; the console shows its last four characters. |
| `AX_ANTHROPIC_API_KEY_PRECHECK`, `AX_ANTHROPIC_API_KEY_REPORT`, `AX_ANTHROPIC_API_KEY_WORK` | unset | A key for one task, used instead of `AX_ANTHROPIC_API_KEY` for it |
| `AX_RUNNER_TOKEN` | unset | Set, the AI jobs wait for a runner (`ax-api runner`) instead of running in the server; at least 32 characters, the same on both |
| `AX_RUNNER_SERVER` | (runner) | The API as the runner reaches it; Compose: `http://ax-backend:8080` |
| `AX_GITHUB_TOKEN` | (runner) | Pushes the run's branch, opens its pull request and reads its CI. Contents and Pull requests write, Checks and Commit statuses read, nothing else; protect the project's branch so it cannot merge. |
| `AX_GITHUB_API` | `https://api.github.com` | GitHub's REST API, for the runner and the server's branch lists; GitHub Enterprise: `https://HOST/api/v3` |
| `AX_GITHUB_READ_TOKEN` | unset | Reads a GitHub repository's branches for the project form (`listRepositoryBranches`). Contents read only; not the runner's token. Unset, the form takes a typed branch name. |
| `AX_GITHUB_MERGE_TOKEN` | unset | The server merges a confirmed request's pull request with it, which deploys it through the repository's CI. Contents and Pull requests write only; never the runner's token. The project's branch protection must let it merge (status checks, not approving reviews). Unset, a confirmed request goes back to its developer unmerged, with a note. |
| `AX_MERGE_METHOD` | `squash` | How the server merges: `squash`, `merge` or `rebase` |
| `AX_RUNNER_TIMEOUT` | `30m` | (runner) How long one agent run may take |
| `AX_RUNNER_CI_TIMEOUT` | `30m` | (runner) How long a work run waits for its pull request's CI, preview deployment included, before handing it to the developer anyway; `0` does not wait |
| `AX_RUNNER_WORKDIR` | temp dir | (runner) Where clones go, one directory per job, removed after |
| `AX_CLAUDE_BIN` | `claude` | (runner) The Claude Code command |
| `AX_AI_PROVIDER` | `stub` | Who writes reports: `stub`, or `anthropic` (Claude; needs a key). Neither changes code; work runs need the runner (`AX_RUNNER_TOKEN`), which then takes reports too. |
| `AX_SCOPE_CHECK` | `false` | After a feasible or conditional report the requester confirms the AI's reading before review. Keep it equal to the frontend's `appConfig.workflow.scopeCheck`. |
| `AX_TIME_ZONE` | `Asia/Seoul` | The business calendar (IANA name): "today" for desired dates, the day a request went live, delays and monthly totals. Keep it equal to the frontend's `appConfig.organization.timeZone`; the server refuses to start with a name PostgreSQL does not know. |
| `AX_DRAFTS_PER_ACCOUNT` | `20` | How many saved drafts one person may keep. Keep it equal to the frontend's `drafts.maxPerAccount`. |
| `AX_UPLOAD_DIR` | `uploads` | Where uploaded attachments are kept, created if missing. Compose keeps them in the `uploads` volume. |
| `AX_PUBLIC_PATH` | `/api` | The path the browser puts before this server's routes (`VITE_API_BASE_URL` of the frontend build). Attachment links start with it. |
| `RUST_LOG` | `info` | Log filter |

Probes: `GET /healthz` (process, version and pinned contract commit) and `GET /readyz` (database reachable) sit at the root whatever `AX_BASE_PATH` is.

## Layout

```
crates/contract   the vendored contract: operations, error codes, pinned commit
crates/api        the HTTP server (axum): routing, ApiError, Accept-Language, probes,
                  sign-in, roles, people and teams, the ax-api CLI;
                  migrations/ holds the SQL schema
contract/         openapi.json + SOURCE (pinned frontend commit)
deploy/           Dockerfiles, compose.yaml (db, ax-backend, web, and ax-runner under
                  --profile runner) and .env.example
scripts/          cargo.sh, sync-contract.sh, smoke.sh
```

## Rules this repository keeps

- Nothing organisation-specific: no internal hosts, project names, request data or keys. Organisation settings come from configuration. CI scans the history for secrets.
- Error messages, notifications and AI-written text come back in the request's `Accept-Language` (`ko` or `en`).
- The AI never merges, never approves its own wiki edits, and never moves a request past a human checkpoint — the same rule as the frontend. The server merges a pull request only after the requester confirms it, and only the commit the developer tested.

## License

MIT
