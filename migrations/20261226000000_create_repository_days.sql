set local lock_timeout = '1s';

-- The end-of-day state of each repository on a closed day, in small codes: state 0 never
-- integrated, 1 unknown, 2 current, 3 pending, 4 overdue; verdict 0 pass, 1 fail, 2 error;
-- monitoring 0 lenient, 1 ignored, null full; seen a mask of 1 failing, 2 waived, 4 lenient and
-- 8 ignored.
create table repository_days (
    repository text not null check (char_length(repository) between 1 and 2048),
    day date not null,
    state smallint check (state between 0 and 4),
    verdict smallint check (verdict between 0 and 2),
    monitoring smallint check (monitoring between 0 and 1),
    met smallint not null check (met >= 0),
    failing smallint not null check (failing >= 0),
    outdated smallint not null check (outdated >= 0),
    missing smallint not null check (missing >= 0),
    no_evidence smallint not null check (no_evidence >= 0),
    waived smallint not null check (waived >= 0),
    seen smallint not null check (seen between 0 and 15),
    primary key (repository, day)
);

-- The last day whose rows are written, in at most one row.
create table repository_days_closed (
    only_row boolean primary key default true check (only_row),
    last_day date not null
);
