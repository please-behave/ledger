create table repository_current_rule_set_completeness (
    repository text not null check (char_length(repository) between 1 and 256),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    version text not null check (
        char_length(version) <= 64
        and version ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'
    ),
    attestation_id uuid not null references attestations (id),
    registered boolean not null,
    complete boolean not null,
    non_passing_members jsonb not null default '[]'::jsonb
        check (jsonb_typeof(non_passing_members) = 'array'),
    check (registered or (not complete and non_passing_members = '[]'::jsonb)),
    primary key (repository, rule_set_source, rule_set_path, rule_set_id, version)
);

create index repository_current_rule_set_completeness_set_idx
    on repository_current_rule_set_completeness (rule_set_source, rule_set_path, rule_set_id, version);
