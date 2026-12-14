create table repository_policy_requirements (
    repository text not null check (char_length(repository) between 1 and 256),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    evidenced boolean not null,
    primary key (repository, rule_set_source, rule_set_path, rule_set_id)
);

create table repository_policy_requirement_stages (
    repository text not null,
    rule_set_source text not null,
    rule_set_path text not null,
    rule_set_id text not null,
    policy_source text not null check (char_length(policy_source) between 1 and 256),
    policy_path text not null check (char_length(policy_path) between 1 and 256),
    policy_ref text not null check (char_length(policy_ref) between 1 and 255),
    policy_version text not null,
    assignment integer not null check (assignment >= 0),
    stage_date date not null,
    minimum_version text not null check (
        char_length(minimum_version) <= 64
        and minimum_version collate "C" ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'
    ),
    minimum_version_key numeric[] generated always as (
        array[split_part(minimum_version, '.', 1)::numeric,
              split_part(minimum_version, '.', 2)::numeric,
              coalesce(nullif(split_part(minimum_version, '.', 3), '')::numeric, 0)]
    ) stored not null,
    primary key (repository, rule_set_source, rule_set_path, rule_set_id,
                 policy_source, policy_path, policy_ref, assignment, stage_date),
    foreign key (repository, rule_set_source, rule_set_path, rule_set_id)
        references repository_policy_requirements (repository, rule_set_source, rule_set_path, rule_set_id)
        on delete cascade
);
