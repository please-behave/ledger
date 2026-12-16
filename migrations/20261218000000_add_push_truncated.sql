set local lock_timeout = '1s';

alter table pushes add column truncated boolean;
