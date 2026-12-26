-- The next release writes the policy source, path and ref of a kept row no more.
set local lock_timeout = '1s';

alter table repository_policy_requirement_stages
    drop constraint repository_policy_requirement_stages_pkey,
    add constraint repository_policy_requirement_stages_pkey primary key
        using index repository_policy_requirement_stages_policy_state_idx,
    alter column policy_source drop not null,
    alter column policy_path drop not null,
    alter column policy_ref drop not null;

-- The primary key requires a policy state from now on. Until then the check spares it a scan.
alter table repository_policy_requirement_stages
    drop constraint repository_policy_requirement_stages_policy_state_check;

alter table repository_policy_waivers
    alter column policy_source drop not null,
    alter column policy_path drop not null,
    alter column policy_ref drop not null;
