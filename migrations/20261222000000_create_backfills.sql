set local lock_timeout = '1s';

create table backfills (
    name text primary key check (name <> ''),
    resume_after text not null default '',
    completed_at timestamptz
);
