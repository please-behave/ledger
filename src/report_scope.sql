-- Requires the CTEs `visible` and `filtered` (column `repository`) and the viewer ($1, $2) that
-- `visible` reads. $3 is the kind of the scope: `repository`, `policy`, `rule_set` or `selection`.
-- $4 to $6 are its identity: the repository; the policy's source, path and ref; the Rule Set's
-- source, path and ID; for a selection the platform, host and owner of its organization filter,
-- or null without one. $9 is the `mine` filter of a selection; `filtered` holds the visible
-- repositories that its class ($10 to $13) and property ($14, $15) filters select. $7 and $8 are
-- the first and the last day of the period. $16 is whether the repositories archived today count,
-- as on the repository overview; without it they are left out also for past days, as visibility
-- applies today's access to the past. `scoped` holds the visible repositories of the scope
-- and `scoped_sets` the Rule Sets that a policy or Rule Set scope counts. The custom plan of each
-- request folds the case on its kind and the filters, so that only the branch of that kind and the
-- filters in use run.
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
), pushable as (
    -- The repositories whose fresh stored access lists the viewer with push access or more, the
    -- rule of `viewer_permission` on the repository overview.
    select inventory.repository
    from repository_access_users as person
    join repository_access as access using (platform, host, owner, name)
    join repository_inventory as inventory using (platform, host, owner, name)
    where $3 = 'selection' and $9::boolean
      and person.user_id = $1
      and access.read_at >= now() - make_interval(secs => $2)
      and person.permission in ('push', 'maintain', 'admin')
      and inventory.gone_at is null
), scoped as materialized (
    select i.platform, i.host, i.owner, i.repository
    from repository_inventory as i
    where i.repository in (select repository from visible)
      and (not i.archived or $16::boolean)
      and case $3
          when 'selection' then
              ($4::text is null or (i.platform, i.host, i.owner) = ($4, $5, $6))
              and (not $9::boolean or i.repository in (select repository from pushable))
              and ($10::text is null and $14::text is null
                   or i.repository in (select repository from filtered))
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
