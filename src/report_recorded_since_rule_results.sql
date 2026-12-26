-- Requires the CTEs of `report_scope.sql`. The day of the earliest first run of a rule of the repositories in
-- scope, per owner, for the owners that have one.
recorded as (
    select s.platform, s.host, s.owner, min(earliest.moment::date) as recorded_since
    from scoped as s
    cross join lateral (
        select t.first_run_at as moment
        from rule_result_totals as t
        where t.repository_id = s.repository_id
        order by t.first_run_at
        limit 1
    ) as earliest
    group by s.platform, s.host, s.owner
)
select platform, host, owner, recorded_since from recorded
