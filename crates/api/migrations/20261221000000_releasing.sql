-- People act three times: the developer approves the work, tests it on the
-- merge request's preview, and the requester confirms. The confirmation leaves
-- a request `releasing`, where this server merges the merge request, which
-- deploys it. Nobody schedules a release any more.

-- Where the repository's CI deploys each pull request: an http(s) URL in
-- which {pr} and {branch} are filled in. Null: the project names none.
alter table projects add column repository_preview_url text
    check (repository_preview_url is null
           or (length(repository_preview_url) <= 500 and repository_preview_url ~ '^https?://\S+$'));

-- `releasing` replaces `release_scheduled`. A request its requester confirmed
-- under the earlier flow was waiting for a release date; it waits for their
-- confirmation again, which now merges it.
alter table requests drop constraint requests_status_check;
update requests set status = 'verification', details = details - 'release' where status = 'release_scheduled';
alter table requests add constraint requests_status_check check (status in (
    'submitted', 'reporting', 'scope_check', 'review', 'info_needed', 'rejected', 'in_progress',
    'code_review', 'verification', 'changes_requested', 'releasing', 'done', 'cancelled'));

-- What the contract no longer has: the planned date and its note, and the
-- requester's reaction to a preview.
update requests set details = jsonb_set(details, '{release}', (details -> 'release') - 'scheduledDate' - 'note')
 where jsonb_typeof(details -> 'release') = 'object';
update requests set details = details #- '{work,previewFeedback}' where details -> 'work' ? 'previewFeedback';

-- The merges this server runs, one per confirmation. Kept apart from the AI's
-- jobs: a runner never takes one, and nothing here is booked as AI usage.
-- Claimed with FOR UPDATE SKIP LOCKED and a lease, like the AI's jobs, so
-- several server instances never merge one request twice. `lang` is the
-- language of the person who confirmed: a failure's reason is written in it.
create table merges (
    id          bigint generated always as identity primary key,
    request_id  bigint not null references requests (id) on delete cascade,
    lang        text not null check (lang in ('ko', 'en')),
    status      text not null default 'queued' check (status in ('queued', 'running', 'done', 'failed')),
    attempts    integer not null default 0,
    run_after   timestamptz not null default now(),
    lease_until timestamptz,
    created_at  timestamptz not null default now(),
    started_at  timestamptz,
    finished_at timestamptz,
    error       text
);

create unique index merges_one_open_idx on merges (request_id) where status in ('queued', 'running');
create index merges_queued_idx on merges (run_after, id) where status = 'queued';
