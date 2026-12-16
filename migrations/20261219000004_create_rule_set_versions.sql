set local lock_timeout = '1s';

create table rule_set_versions_seen (
    repository text not null check (char_length(repository) between 1 and 256),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    version text not null check (version <> ''),
    first_seen_at timestamptz not null,
    last_seen_at timestamptz not null,
    primary key (repository, rule_set_source, rule_set_path, rule_set_id, version)
);
