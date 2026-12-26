-- The kept stages of two policies stay apart by their states, also when a deleted repository and the
-- one that took its name have the same source.
set local lock_timeout = '1s';

update repository_policy_requirement_stages as s
set policy_state = (
    select id from policy_states as p
    where (p.source, p.path, p.ref) = (s.policy_source, s.policy_path, s.policy_ref)
      and p.became_current
    order by p.registered_at desc, p.id desc
    limit 1)
where s.policy_state is null;

alter table repository_policy_requirement_stages
    add constraint repository_policy_requirement_stages_policy_state_check
        check (policy_state is not null) not valid;
