-- Requires the CTEs of `report_scope.sql`. The UTC day of the earliest state interval that has begun of the repositories in
-- scope, per owner, for the owners that have one.
recorded as (
    select s.platform, s.host, s.owner, min((earliest.moment at time zone 'utc')::date) as recorded_since
    from scoped as s
    cross join lateral (
        select i.valid_from as moment
        from repository_state_intervals as i
        where i.repository = s.repository and i.valid_from <= now()
        order by i.valid_from
        limit 1
    ) as earliest
    group by s.platform, s.host, s.owner
)
select platform, host, owner, recorded_since from recorded
