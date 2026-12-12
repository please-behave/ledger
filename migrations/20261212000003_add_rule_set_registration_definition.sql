set local lock_timeout = '1s';

alter table rule_set_registrations
    add column definition json,
    drop constraint rule_set_registrations_digest_check,
    add constraint rule_set_registrations_digest_format_check
        check (digest ~ '^v[12]:sha256:[0-9a-f]{64}$') not valid;
