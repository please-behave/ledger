set local lock_timeout = '1s';

alter table repository_policy_requirement_stages drop column policy_version;

alter table repository_policy_waivers drop column policy_version;
