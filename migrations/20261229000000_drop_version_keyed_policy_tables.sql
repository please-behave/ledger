set local lock_timeout = '1s';

do $$
begin
    if exists (
        select 1 from policy_registrations as r
        where not exists (
            select 1 from policy_states as s
            where (s.source, s.path, s.ref) = (r.source, r.path, r.ref)
              and s.registered_at = r.registered_at and s.digest = r.digest
        )
    ) then
        raise exception 'policy registrations without a policy state remain: run the migrate subcommand of ledger 2 first';
    end if;
end
$$;

drop table policy_waivers, policy_assignment_stages, policy_assignment_classes, policy_assignments,
    policy_class_values, policy_classes, policy_registrations;
