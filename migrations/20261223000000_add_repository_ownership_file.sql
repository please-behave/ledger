set local lock_timeout = '1s';

alter table repository_inventory add column ownership_file text;
