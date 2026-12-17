-- Requires the CTE `visible` (column `repository`). $3 is the kind of the scope (`owner`,
-- `repository`, `policy` or `rule_set`), $4 to $6 its identity (platform, host and owner; the
-- repository; the policy's source, path and ref; the Rule Set's source, path and ID), $7 and $8 the
-- first and the last day of the period. `scoped` holds the visible repositories of the scope and
-- `scoped_sets` the Rule Sets that a policy or Rule Set scope counts. The custom plan of each
-- request folds the case on its kind, so that only the branch of that kind runs.
period as (
    select $7::date::timestamp at time zone 'utc' as starts,
           ($8::date + 1)::timestamp at time zone 'utc' as ends
), bound_owners as (
    select platform, host, owner
    from policy_binding_events
    where $3 = 'policy' and (source, path, ref) = ($4, $5, $6)
      and occurred_at < (select ends from period)
    group by platform, host, owner
    having bool_or(occurred_at >= (select starts from period))
        or (array_agg(event order by occurred_at desc, id desc)
                filter (where occurred_at < (select starts from period)))[1] = 'bound'
), scoped_sets as (
    select distinct rule_set_source, rule_set_path, rule_set_id
    from policy_assignments
    where $3 = 'policy' and (source, path, ref) = ($4, $5, $6)
    union
    select $4, $5, $6 where $3 = 'rule_set'
), scoped as materialized (
    select i.platform, i.host, i.owner, i.repository
    from repository_inventory as i
    where i.repository in (select repository from visible)
      and case $3
          when 'owner' then (i.platform, i.host, i.owner) = ($4, $5, $6)
          when 'repository' then i.repository = $4
          when 'policy' then (i.platform, i.host, i.owner) in (
              select platform, host, owner from bound_owners)
          else exists (
              select 1 from repository_state_intervals as s
              where s.repository = i.repository
                and s.dimension = 'rule_set'
                and coalesce(s.rule_set_source, '') = $4
                and coalesce(s.rule_set_path, '') = $5
                and coalesce(s.rule_set_id, '') = $6
                and s.valid_from <= now()
                and s.valid_from < (select ends from period))
      end
)
