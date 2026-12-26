-- Requires the CTEs of `report_scope.sql`. The day of the earliest first check of a commit of the repositories in
-- scope, per owner, for the owners that have one.
recorded as (
    select s.platform, s.host, s.owner, min(earliest.moment::date) as recorded_since
    from scoped as s
    cross join lateral (
        select c.first_check_at as moment
        from commit_summaries as c
        where c.repository_id = s.repository_id and c.first_check_at is not null
        order by c.first_check_at
        limit 1
    ) as earliest
    group by s.platform, s.host, s.owner
)
select platform, host, owner, recorded_since from recorded
