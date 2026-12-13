create table repository_properties (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    properties jsonb not null check (jsonb_typeof(properties) = 'object'),
    since timestamptz not null,
    coverage text not null check (coverage in ('known', 'unknown')),
    primary key (platform, host, owner, name)
);

create table repository_property_history (
    id bigint generated always as identity primary key,
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    properties jsonb not null check (jsonb_typeof(properties) = 'object'),
    coverage text not null check (coverage in ('known', 'unknown')),
    observed_at timestamptz not null
);
