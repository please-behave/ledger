create table repository_current_observation_gaps (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    repository text generated always as (host || '/' || owner || '/' || name) stored,
    first_uncovered_at timestamptz,
    observed_heads_since_evidence bigint not null check (observed_heads_since_evidence >= 0),
    check ((observed_heads_since_evidence > 0) = (first_uncovered_at is not null)),
    primary key (platform, host, owner, name)
);
