-- Every repository has an identity of its own (why:DEC-0081). `platform` is null until a collector
-- has registered it, and `platform_id` until a collector has reported its number.
create table repositories (
    id bigint generated always as identity primary key,
    name text not null check (name <> ''),
    platform text check (platform <> ''),
    host text check (host <> '' and position('/' in host) = 0),
    platform_id bigint check (platform_id > 0),
    named_at timestamptz,
    created_at timestamptz not null default now(),
    check ((platform is null) = (host is null)),
    check ((platform is null) = (named_at is null)),
    check (platform_id is null or platform is not null),
    unique (platform, host, platform_id)
);

-- The repository that holds a name, or that held it last.
create table repository_names (
    name text primary key check (name <> ''),
    repository_id bigint not null references repositories (id)
);

create index repository_names_repository_idx on repository_names (repository_id);

-- The repository a record belongs to. The share lock on its name makes a record wait for a sync that
-- gives the name to another repository, and the advisory lock lets only one record create it.
create function identify_repository(received_name text) returns bigint
language plpgsql as $$
declare
    identified bigint;
begin
    select repository_id into identified
    from repository_names where name = received_name for share;
    if identified is null then
        perform pg_advisory_xact_lock(hashtextextended('repository-name/' || received_name, 0));
        select repository_id into identified
        from repository_names where name = received_name for share;
    end if;
    if identified is null then
        insert into repositories (name) values (received_name) returning id into identified;
        insert into repository_names (name, repository_id) values (received_name, identified);
    end if;
    return identified;
end
$$;

create function identify_record() returns trigger
language plpgsql as $$
begin
    new.repository_id := identify_repository(new.repository);
    return new;
end
$$;

-- For platform facts: their generated repository name is not computed yet in a before trigger.
create function identify_platform_fact() returns trigger
language plpgsql as $$
begin
    new.repository_id := identify_repository(new.host || '/' || new.owner || '/' || new.name);
    return new;
end
$$;
