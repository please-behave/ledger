-- Requires the CTE `selected` (column `repository_id`) and the kept requirements of those
-- repositories. The dates after today on which the requirement of a Rule Set changes: a stage that
-- raises the strictest minimum above every earlier one, as the repository policy read announces
-- it, and the end of the waiver of a Rule Set that a stage in force on that date requires.
change_day as (
    select statement_timestamp()::date as today
), later_stages as materialized (
    select distinct s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id, s.stage_date
    from repository_policy_requirement_stages as s
    where s.repository_id in (select repository_id from selected)
      and s.stage_date > (select today from change_day)
), later_waivers as materialized (
    select w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.expires
    from repository_policy_waivers as w
    where w.repository_id in (select repository_id from selected)
      and w.expires > (select today from change_day)
), change_dates as materialized (
    select repository_id, rule_set_source, rule_set_path, rule_set_id, stage_date as day
    from later_stages
    union
    select repository_id, rule_set_source, rule_set_path, rule_set_id, expires from later_waivers
    union
    select repository_id, rule_set_source, rule_set_path, rule_set_id, (select today from change_day)
    from later_stages
), assigned as (
    select distinct on (d.repository_id, d.rule_set_source, d.rule_set_path, d.rule_set_id, d.day,
                        s.policy_source, s.policy_path, s.policy_ref, s.assignment)
           d.*, s.minimum_version, s.minimum_version_key
    from change_dates as d
    join repository_policy_requirement_stages as s
      on (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
         = (d.repository_id, d.rule_set_source, d.rule_set_path, d.rule_set_id)
     and s.stage_date <= d.day
    order by d.repository_id, d.rule_set_source, d.rule_set_path, d.rule_set_id, d.day,
             s.policy_source, s.policy_path, s.policy_ref, s.assignment, s.stage_date desc
), strictest as (
    select distinct on (repository_id, rule_set_source, rule_set_path, rule_set_id, day) *
    from assigned
    order by repository_id, rule_set_source, rule_set_path, rule_set_id, day,
             minimum_version_key desc, minimum_version
), compared as materialized (
    select s.*,
           max(s.minimum_version_key) over (
               partition by s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id
               order by s.day rows between unbounded preceding and 1 preceding
           ) as earlier_key
    from strictest as s
), policy_changes as (
    select repository_id, day, 'stage' as kind, rule_set_source, rule_set_path, rule_set_id,
           minimum_version
    from compared
    where day > (select today from change_day)
      and (earlier_key is null or minimum_version_key > earlier_key)
    union all
    select c.repository_id, c.day, 'waiver_end', c.rule_set_source, c.rule_set_path, c.rule_set_id,
           c.minimum_version
    from compared as c
    join later_waivers as w
      on (w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.expires)
         = (c.repository_id, c.rule_set_source, c.rule_set_path, c.rule_set_id, c.day)
)
