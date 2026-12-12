set local lock_timeout = '1s';

alter table rule_registrations validate constraint rule_registrations_version_format_check;
alter table rule_set_registrations validate constraint rule_set_registrations_version_format_check;
