set local lock_timeout = '1s';

create table commit_summaries (
    repository text not null check (char_length(repository) between 1 and 256),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    first_push_at timestamptz,
    first_check_at timestamptz,
    primary key (repository, commit_sha)
);

create table commit_summary_runs (
    repository text not null check (char_length(repository) between 1 and 256),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    execution_point text not null check (execution_point <> ''),
    runs bigint not null default 0 check (runs >= 0),
    runs_not_passed bigint not null default 0 check (runs_not_passed >= 0 and runs_not_passed <= runs),
    primary key (repository, commit_sha, execution_point)
);
