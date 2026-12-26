-- Requires the CTE `assignment_stages`: the rows of `repository_policy_requirement_stages` of the
-- repositories to evaluate for the assignments to evaluate. The caller reads them, because the
-- cheap way depends on which side is narrow: a few repositories are read by key, one assignment of
-- many repositories by a scan that keeps only its rows. It reads the kept requirements and waivers
-- and no other policy state: per repository and assignment the stage in force today, so that
-- `requirements` follows `policy_outcome.sql` for the outcome against that assignment alone, and
-- the next stage with whether the repository is ready for it, as the detail read decides readiness.
-- Every repository keeps every stage of an assignment that applies to it, once per Rule Set, so the
-- days of the stage in force and of the next one are the same for all repositories of an
-- assignment, and the rows of one day count them. The planner estimates almost no rows for the
-- intermediate results, so they are aggregated by hashing instead of sorted, and the evidence of a
-- repository is looked up in a hashed set instead of joined.
assignment_today as (
    select statement_timestamp()::date as day
), stage_counts as materialized (
    select policy_source, policy_path, policy_ref, assignment, stage_date, count(*) as repositories
    from assignment_stages
    group by policy_source, policy_path, policy_ref, assignment, stage_date
), stage_days as materialized (
    select policy_source, policy_path, policy_ref, assignment,
           max(repositories) as repositories,
           max(stage_date) filter (where stage_date <= (select day from assignment_today)) as current_day,
           min(stage_date) filter (where stage_date > (select day from assignment_today)) as next_day
    from stage_counts
    group by policy_source, policy_path, policy_ref, assignment
), evidenced_repositories as materialized (
    select distinct k.repository_id
    from repository_policy_requirements as k
    where k.repository_id = any (array(select repository_id from assignment_stages group by repository_id))
      and k.evidenced
), upcoming as materialized (
    select s.*
    from assignment_stages as s
    join stage_days as d using (policy_source, policy_path, policy_ref, assignment)
    where s.stage_date = d.next_day
), upcoming_readiness as materialized (
    select u.repository_id, u.policy_source, u.policy_path, u.policy_ref, u.assignment,
           u.repository_id in (select repository_id from evidenced_repositories) and exists (
               select 1
               from repository_current_rule_set_completeness as c
               where c.repository_id = u.repository_id
                 and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
                     = (u.rule_set_source, u.rule_set_path, u.rule_set_id)
                 and c.registered and c.complete
                 and array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                           coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)]
                     >= u.minimum_version_key
           ) as ready
    from upcoming as u
), requirements as materialized (
    select q.*, q.repository_id in (select repository_id from evidenced_repositories) as evidenced,
           w.reason as waiver_reason, w.expires as waiver_expires
    from (
        select s.*
        from assignment_stages as s
        join stage_days as d using (policy_source, policy_path, policy_ref, assignment)
        where s.stage_date = d.current_day
    ) as q
    left join repository_policy_waivers as w
      on (w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (q.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id)
     and w.expires > (select day from assignment_today)
)
