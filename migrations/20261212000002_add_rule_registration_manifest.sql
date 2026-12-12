set local lock_timeout = '1s';

alter table rule_registrations
    add column definition json,
    add column file_manifest json;
