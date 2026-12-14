create table repository_current_evidenced_heads (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    repository text generated always as (host || '/' || owner || '/' || name) stored,
    branch text not null check (branch <> ''),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    observed_at timestamptz not null,
    primary key (platform, host, owner, name)
);
