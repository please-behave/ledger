-- Requires the CTEs `kept_stages` (the rows of `repository_policy_requirement_stages` of the
-- repositories to evaluate) and `selected` (columns `policy_source`, `policy_path`, `policy_ref`,
-- `assignment`). The caller reads the kept stages, because the cheap way depends on which side is
-- narrow: a few repositories are read by key, one assignment of many repositories by a scan that
-- keeps only its rows. It reads the kept requirements and waivers and no other policy state: per
-- repository and selected assignment the stage in force today, so that `requirements` follows
-- `policy_outcome.sql` for the outcome against that assignment alone, and the next stage with
-- whether the repository is ready for it, as the detail read decides readiness.
assignment_today as (
    select (statement_timestamp() at time zone 'utc')::date as day
), assignment_stages as materialized (
    select s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id,
           s.policy_source, s.policy_path, s.policy_ref, s.assignment,
           s.stage_date, s.minimum_version_key
    from kept_stages as s
    join selected as w
      on (w.policy_source, w.policy_path, w.policy_ref, w.assignment)
         = (s.policy_source, s.policy_path, s.policy_ref, s.assignment)
), upcoming as materialized (
    select distinct on (repository, rule_set_source, rule_set_path, rule_set_id,
                        policy_source, policy_path, policy_ref, assignment)
           *
    from assignment_stages
    where stage_date > (select day from assignment_today)
    order by repository, rule_set_source, rule_set_path, rule_set_id,
             policy_source, policy_path, policy_ref, assignment, stage_date
), upcoming_readiness as materialized (
    select u.repository, u.policy_source, u.policy_path, u.policy_ref, u.assignment,
           k.evidenced and exists (
               select 1
               from repository_current_rule_set_completeness as c
               where c.repository = u.repository
                 and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
                     = (u.rule_set_source, u.rule_set_path, u.rule_set_id)
                 and c.registered and c.complete
                 and array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                           coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)]
                     >= u.minimum_version_key
           ) as ready
    from upcoming as u
    join repository_policy_requirements as k
      using (repository, rule_set_source, rule_set_path, rule_set_id)
), requirements as materialized (
    select q.*, k.evidenced, w.reason as waiver_reason, w.expires as waiver_expires
    from (
        select distinct on (repository, rule_set_source, rule_set_path, rule_set_id,
                            policy_source, policy_path, policy_ref, assignment)
               *
        from assignment_stages
        where stage_date <= (select day from assignment_today)
        order by repository, rule_set_source, rule_set_path, rule_set_id,
                 policy_source, policy_path, policy_ref, assignment, stage_date desc
    ) as q
    join repository_policy_requirements as k
      using (repository, rule_set_source, rule_set_path, rule_set_id)
    left join repository_policy_waivers as w
      on (w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (q.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id)
     and w.expires > (select day from assignment_today)
)
