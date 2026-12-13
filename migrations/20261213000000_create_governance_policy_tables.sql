create table owner_administrators (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    read_at timestamptz not null,
    coverage text not null check (coverage in ('known', 'unknown')),
    primary key (platform, host, owner)
);

create table owner_administrator_users (
    platform text not null,
    host text not null,
    owner text not null,
    user_id bigint not null check (user_id > 0),
    primary key (platform, host, owner, user_id),
    foreign key (platform, host, owner)
        references owner_administrators (platform, host, owner)
);

create table policy_registrations (
    source text not null check (char_length(source) between 1 and 256),
    path text not null check (char_length(path) between 1 and 256),
    ref text not null check (char_length(ref) between 1 and 255),
    version text not null check (
        char_length(version) <= 64
        and version collate "C" ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'
    ),
    version_key numeric[] generated always as (
        array[split_part(version, '.', 1)::numeric,
              split_part(version, '.', 2)::numeric,
              coalesce(nullif(split_part(version, '.', 3), '')::numeric, 0)]
    ) stored not null,
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    document jsonb not null,
    digest text not null,
    sender text not null check (sender <> ''),
    registered_at timestamptz not null default now()
);

create table policy_binding_events (
    id bigint generated always as identity primary key,
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    source text not null check (char_length(source) between 1 and 256),
    path text not null check (char_length(path) between 1 and 256),
    ref text not null check (char_length(ref) between 1 and 255),
    event text not null check (event in ('bound', 'unbound')),
    actor_id bigint not null check (actor_id > 0),
    actor_name text not null check (actor_name <> ''),
    occurred_at timestamptz not null default statement_timestamp()
);
