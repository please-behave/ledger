set local lock_timeout = '1s';

alter table attestations add column run_id uuid;

create table commit_links (
    id bigint generated always as identity primary key,
    run_id uuid not null,
    repository text not null check (repository <> ''),
    sender text not null check (sender <> ''),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$')
);
