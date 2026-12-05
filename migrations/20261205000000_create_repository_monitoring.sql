create table repository_monitoring (
    repository text primary key check (repository ~ '^[^/]+/[^/]+/[^/]+$'),
    mode text not null check (mode in ('lenient', 'ignored')),
    note text not null check (char_length(note) <= 1000 and note ~ '[^[:space:]]'),
    set_by text not null check (set_by <> ''),
    set_by_name text not null check (set_by_name <> ''),
    set_at timestamptz not null
);
