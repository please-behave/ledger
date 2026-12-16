set local lock_timeout = '1s';

create table repository_state_intervals (
    id bigint generated always as identity primary key,
    repository text not null check (char_length(repository) between 1 and 256),
    dimension text not null check (dimension in ('status', 'rule_set')),
    rule_set_source text check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text check (char_length(rule_set_id) between 1 and 128),
    outcome text not null check (char_length(outcome) between 1 and 64),
    step integer check (step >= 0),
    valid_from timestamptz not null,
    forecast boolean not null default false,
    written_at timestamptz not null default now(),
    check ((dimension = 'status') = (rule_set_source is null and rule_set_path is null and rule_set_id is null)),
    check (dimension = 'status' or (rule_set_source is not null and rule_set_path is not null and rule_set_id is not null))
);
