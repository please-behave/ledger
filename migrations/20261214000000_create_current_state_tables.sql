create table repository_current_attestations (
    repository text not null check (repository <> ''),
    execution_points text[] not null,
    context text check (char_length(context) between 1 and 128),
    attestation_id uuid not null references attestations (id),
    sender text not null,
    commit_sha text check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    overall text not null check (overall in ('PASS', 'FAIL', 'ERROR')),
    received_at timestamptz not null
);

create unique index repository_current_attestations_key_idx
    on repository_current_attestations (repository, execution_points, coalesce(context, ''));

create table repository_current_deployments (
    repository text not null check (repository <> ''),
    sender text not null,
    target_name text not null,
    deployment_event_id bigint not null references deployment_events (id),
    version text check (char_length(version) between 1 and 256),
    commit_sha text check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    received_at timestamptz not null,
    check ((version is null) <> (commit_sha is null)),
    primary key (repository, sender, target_name),
    foreign key (sender, target_name) references deployment_targets (owner, name)
);

create table repository_current_releases (
    repository text primary key check (char_length(repository) between 1 and 256),
    version text not null check (char_length(version) between 1 and 256),
    commit_sha text not null check (commit_sha ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    received_at timestamptz not null,
    foreign key (repository, version) references release_facts (repository, version)
);

create table repository_current_heads (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    repository text generated always as (host || '/' || owner || '/' || name) stored,
    branch text not null check (branch <> ''),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    committed_at timestamptz not null,
    observed_at timestamptz not null,
    primary key (platform, host, owner, name)
);
