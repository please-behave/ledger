create table repository_access (
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    coverage text not null check (coverage in ('all', 'administrators')),
    read_at timestamptz not null,
    primary key (platform, host, owner, name),
    foreign key (platform, host, owner, name)
        references repository_inventory (platform, host, owner, name)
);

create table repository_access_users (
    platform text not null,
    host text not null,
    owner text not null,
    name text not null,
    user_id bigint not null check (user_id > 0),
    permission text not null check (permission in ('pull', 'triage', 'push', 'maintain', 'admin')),
    administrator boolean not null,
    primary key (platform, host, owner, name, user_id),
    foreign key (platform, host, owner, name)
        references repository_access (platform, host, owner, name)
);
