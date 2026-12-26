set local lock_timeout = '1s';

alter table repository_inventory add column platform_id bigint;
