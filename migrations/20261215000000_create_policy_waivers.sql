set local lock_timeout = '1s';

create table policy_waivers (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
    repository text not null check (char_length(repository) between 1 and 256),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    reason text not null check (char_length(reason) between 1 and 1024),
    expires date not null,
    primary key (source, path, ref, version_key, repository, rule_set_source, rule_set_path, rule_set_id),
    foreign key (source, path, ref, version_key)
        references policy_registrations (source, path, ref, version_key)
);

create table repository_policy_waivers (
    repository text not null,
    rule_set_source text not null,
    rule_set_path text not null,
    rule_set_id text not null,
    policy_source text not null check (char_length(policy_source) between 1 and 256),
    policy_path text not null check (char_length(policy_path) between 1 and 256),
    policy_ref text not null check (char_length(policy_ref) between 1 and 255),
    policy_version text not null,
    reason text not null check (char_length(reason) between 1 and 1024),
    expires date not null,
    primary key (repository, rule_set_source, rule_set_path, rule_set_id),
    foreign key (repository, rule_set_source, rule_set_path, rule_set_id)
        references repository_policy_requirements (repository, rule_set_source, rule_set_path, rule_set_id)
        on delete cascade
);

alter table repository_policy_summaries
    drop constraint repository_policy_summaries_outcome_check,
    add constraint repository_policy_summaries_outcome_waived_check
        check (outcome in ('no_evidence', 'missing', 'outdated', 'failing', 'waived', 'met')) not valid;
