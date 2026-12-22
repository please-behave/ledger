set local lock_timeout = '1s';

alter table repository_policy_requirement_stages
    add column policy_state bigint,
    alter column policy_version drop not null;

alter table repository_policy_waivers
    add column policy_state bigint,
    alter column policy_version drop not null;
