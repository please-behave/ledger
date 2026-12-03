set local lock_timeout = '1s';

-- Existing rows already have a commit and acquire a null agent, so no scan is needed.
alter table attestations
    alter column commit_sha drop not null,
    add column agent text,
    add constraint attestations_check_requires_commit
        check (commit_sha is not null or not ('check' = any(execution_points))) not valid,
    add constraint attestations_agent_length
        check (char_length(agent) between 1 and 256) not valid;
