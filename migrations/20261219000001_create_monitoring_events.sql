set local lock_timeout = '1s';

create table repository_monitoring_events (
    id bigint generated always as identity primary key,
    repository text not null check (repository ~ '^[^/]+/[^/]+/[^/]+$'),
    event text not null check (event in ('set', 'clear')),
    mode text check (mode in ('lenient', 'ignored')),
    note text check (char_length(note) <= 1000),
    actor_id text not null check (actor_id <> ''),
    actor_name text not null check (actor_name <> ''),
    occurred_at timestamptz not null,
    check (event = 'clear' or (mode is not null and note is not null))
);
