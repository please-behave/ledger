-- Requires the CTE `repositories` (column `repository`) and the kept requirements of those
-- repositories. A row applies from each date at which a stage of the repository takes force or a
-- waiver expires, and from today. The CTE `requirements` then holds, per such date, repository and Rule Set, the
-- strictest minimum in force, as the evaluation decides it, so that `policy_outcome.sql` follows.
today as (
    select (statement_timestamp() at time zone 'utc')::date as day
), applying as materialized (
    select r.repository, d.applies_from
    from repositories as r
    cross join lateral (
        select day as applies_from from today
        union
        select s.stage_date
        from repository_policy_requirement_stages as s
        where s.repository = r.repository and s.stage_date > (select day from today)
        union
        select w.expires
        from repository_policy_waivers as w
        where w.repository = r.repository and w.expires > (select day from today)
    ) as d
), in_force as materialized (
    select distinct on (a.repository, a.applies_from, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                        s.policy_source, s.policy_path, s.policy_ref, s.assignment)
           a.repository, a.applies_from, s.rule_set_source, s.rule_set_path, s.rule_set_id,
           s.policy_source, s.policy_path, s.policy_ref, s.assignment,
           s.stage_date, s.minimum_version_key
    from applying as a
    join repository_policy_requirement_stages as s
      on s.repository = a.repository and s.stage_date <= a.applies_from
    order by a.repository, a.applies_from, s.rule_set_source, s.rule_set_path, s.rule_set_id,
             s.policy_source, s.policy_path, s.policy_ref, s.assignment, s.stage_date desc
), requirements as materialized (
    select q.*, k.evidenced, w.reason as waiver_reason, w.expires as waiver_expires
    from (
        select distinct on (repository, applies_from, rule_set_source, rule_set_path, rule_set_id) *
        from in_force
        order by repository, applies_from, rule_set_source, rule_set_path, rule_set_id,
                 minimum_version_key desc, stage_date, policy_source, policy_path, policy_ref, assignment
    ) as q
    join repository_policy_requirements as k
      using (repository, rule_set_source, rule_set_path, rule_set_id)
    left join repository_policy_waivers as w
      on (w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (q.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id)
     and w.expires > q.applies_from
)
