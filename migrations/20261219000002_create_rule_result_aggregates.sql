set local lock_timeout = '1s';

-- A result without rule metadata is keyed by its result ID as rule_local_id, with empty source, path and version.
create table rule_result_days (
    repository text not null check (char_length(repository) between 1 and 256),
    day date not null,
    rule_source text not null,
    rule_path text not null,
    rule_local_id text not null check (rule_local_id <> ''),
    rule_version text not null,
    execution_point text not null check (execution_point <> ''),
    runs bigint not null default 0 check (runs >= 0),
    pass_count bigint not null default 0 check (pass_count >= 0),
    fail_count bigint not null default 0 check (fail_count >= 0),
    error_count bigint not null default 0 check (error_count >= 0),
    not_run_count bigint not null default 0 check (not_run_count >= 0),
    warn_count bigint not null default 0 check (warn_count >= 0),
    duration_sum_ms bigint not null default 0 check (duration_sum_ms >= 0),
    duration_count bigint not null default 0 check (duration_count >= 0),
    duration_max_ms integer check (duration_max_ms >= 0),
    primary key (repository, day, rule_source, rule_path, rule_local_id, rule_version, execution_point)
);

create table rule_result_totals (
    repository text not null check (char_length(repository) between 1 and 256),
    rule_source text not null,
    rule_path text not null,
    rule_local_id text not null check (rule_local_id <> ''),
    rule_version text not null,
    execution_point text not null check (execution_point <> ''),
    first_run_at timestamptz not null,
    last_run_at timestamptz not null,
    last_failure_at timestamptz,
    runs bigint not null default 0 check (runs >= 0),
    failures bigint not null default 0 check (failures >= 0),
    primary key (repository, rule_source, rule_path, rule_local_id, rule_version, execution_point)
);
