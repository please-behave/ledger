set local lock_timeout = '1s';

create table pushes (
    id bigint generated always as identity primary key,
    repository text not null check (repository <> ''),
    sender text not null check (sender <> ''),
    run_id uuid,
    received_at timestamptz not null default now()
);

create table push_ref_updates (
    id bigint generated always as identity primary key,
    push_id bigint not null references pushes (id),
    position integer not null check (position >= 0),
    ref_name text not null check (ref_name <> ''),
    old_sha text check (old_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    new_sha text not null check (new_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$')
);

create table push_commits (
    id bigint generated always as identity primary key,
    push_id bigint not null references pushes (id),
    repository text not null check (repository <> ''),
    position integer not null check (position >= 0),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$')
);
