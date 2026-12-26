-- Requires the CTEs `visible`, `filtered` and `pushable` (column `repository_id`) and the viewer
-- ($1, $2) that `visible` and `pushable` read. $3 is the kind of the scope: `repository`, `policy`, `rule_set` or `selection`.
-- $4 to $6 are its identity: a name of the repository; a name of the policy as `policy_source_named` accepts it, its path and ref; the Rule Set's
-- source, path and ID; for a selection the platform, host and owner of its organization filter,
-- or null without one. $9 is the `mine` filter of a selection; `filtered` holds the visible
-- repositories that its class ($10 to $13) and property ($14, $15) filters select. $7 and $8 are
-- the first and the last day of the period. `pushable` holds the viewer's own repositories when
-- `mine` is given. $16 is whether the repositories archived today count,
-- as on the repository overview; without it they are left out also for past days, as visibility
-- applies today's access to the past. A deleted repository counts only in its own scope. `scoped` holds the visible repositories of the scope with their names
-- and `scoped_sets` the Rule Sets that a policy or Rule Set scope counts. The custom plan of each
-- request folds the case on its kind and the filters, so that only the branch of that kind and the
-- filters in use run.
period as (
    select ($7::date - interval '1 microsecond')::timestamptz + interval '1 microsecond' as starts,
           ($8::date + 1 - interval '1 microsecond')::timestamptz + interval '1 microsecond' as ends
), bound_policies as (
    select platform, host, owner, repository_id
    from policy_binding_events
    where $3 = 'policy' and (path, ref) = ($5, $6)
      and policy_source_named(
          $4, repository_id, source, repository_id in (select repository_id from visible))
      and occurred_at < (select ends from period)
    group by platform, host, owner, repository_id
    having bool_or(occurred_at >= (select starts from period))
        or (array_agg(event order by occurred_at desc, id desc)
                filter (where occurred_at < (select starts from period)))[1] = 'bound'
), scoped_sets as (
    select distinct g.rule_set_source, g.rule_set_path, g.rule_set_id
    from policy_states as p
    join policy_state_assignments as g on g.state_id = p.id
    where $3 = 'policy' and (p.path, p.ref) = ($5, $6)
      and p.repository_id in (select repository_id from bound_policies)
    union
    select $4, $5, $6 where $3 = 'rule_set'
), scoped as materialized (
    select i.platform, i.host, i.owner, i.repository_id, r.name as repository
    from repository_inventory as i
    join repositories as r on r.id = i.repository_id
    where i.repository_id in (select repository_id from visible)
      and (not i.archived or $16::boolean)
      and (i.gone_at is null or $3 = 'repository')
      and case $3
          when 'selection' then
              ($4::text is null or (i.platform, i.host, i.owner) = ($4, $5, $6))
              and (not $9::boolean or i.repository_id in (select repository_id from pushable))
              and ($10::text is null and $14::text is null
                   or i.repository_id in (select repository_id from filtered))
          when 'repository' then i.repository_id = (
              select repository_id from repository_names where name = $4)
          when 'policy' then (i.platform, i.host, i.owner) in (
              select platform, host, owner from bound_policies)
          else exists (
              select 1 from repository_state_intervals as s
              where s.repository_id = i.repository_id
                and s.dimension = 'rule_set'
                and coalesce(s.rule_set_source, '') = $4
                and coalesce(s.rule_set_path, '') = $5
                and coalesce(s.rule_set_id, '') = $6
                and s.valid_from <= now()
                and s.valid_from < (select ends from period))
      end
)
