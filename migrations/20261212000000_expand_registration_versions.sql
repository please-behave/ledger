set local lock_timeout = '1s';

alter table rule_registrations
    drop constraint rule_registrations_version_check,
    add constraint rule_registrations_version_format_check
        check (char_length(version) <= 64 and version ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$') not valid;

alter table rule_set_registrations
    drop constraint rule_set_registrations_version_check,
    add constraint rule_set_registrations_version_format_check
        check (char_length(version) <= 64 and version ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$') not valid;
