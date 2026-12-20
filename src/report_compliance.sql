-- Requires the CTEs of `report_scope.sql`, `report_series.sql` and `repository_day_codes.sql`.
-- The state of a day is the one at its end: the newest interval that has begun by then. Each interval of the status, of a counted
-- Rule Set and of the monitoring mode counts on the days from the day it begins up to the day the
-- next one of its series begins, so that an interval replaced on the day it began counts on no day.
-- The statement returns per owner and series the change of the count on each day at which it
-- changes, instead of a row per day and interval, the same for the states of the repositories of a
-- scope that is a set of them, and the number of repositories per owner.
intervals as (
    select platform, host, owner, dimension, outcome,
           (valid_from at time zone 'utc')::date as starts,
           (valid_until at time zone 'utc')::date as ends
    from (select * from status_intervals union all select * from rule_set_intervals) as i
    where valid_from < (select ends from period)
    union all
    select platform, host, owner, 'monitoring', mode, (occurred_at at time zone 'utc')::date,
           (valid_until at time zone 'utc')::date
    from monitoring_events
    where occurred_at < (select ends from period)
), spans as (
    select platform, host, owner, dimension, outcome, greatest(starts, $7::date) as first_day, ends
    from intervals
    where outcome is not null
      and outcome <> 'not_required'
      and (ends is null or (ends > starts and ends > $7::date))
), changes as (
    select platform, host, owner, dimension, outcome, first_day as day, 1 as change from spans
    union all
    select platform, host, owner, dimension, outcome, ends, -1 from spans where ends <= $8::date
), repository_spans as (
    -- For a scope that is a set of repositories, the spans of each repository, so that its state of
    -- `repository_states` is derived on each day at which one of its series changes.
    select repository, dimension, outcome, greatest(starts, $7::date) as first_day, ends
    from (
        select repository, dimension, outcome, (valid_from at time zone 'utc')::date as starts,
               (valid_until at time zone 'utc')::date as ends
        from (select * from status_intervals union all select * from rule_set_intervals) as i
        where valid_from < (select ends from period)
        union all
        select repository, 'monitoring', mode, (occurred_at at time zone 'utc')::date,
               (valid_until at time zone 'utc')::date
        from monitoring_events
        where occurred_at < (select ends from period)
    ) as i
    where $3 in ('selection', 'repository')
      and outcome is not null
      and outcome <> 'not_required'
      and (ends is null or (ends > starts and ends > $7::date))
), state_days as (
    select repository, first_day as day from repository_spans
    union
    select repository, ends from repository_spans where ends <= $8::date
), derived as (
    select d.repository, d.day, rs.name,
           lag(rs.name) over (partition by d.repository order by d.day) as previous
    from state_days as d
    left join lateral (
        select outcome from repository_spans as p
        where p.repository = d.repository and p.dimension = 'status'
          and p.first_day <= d.day and (p.ends is null or p.ends > d.day)
    ) as status on true
    left join lateral (
        select outcome from repository_spans as p
        where p.repository = d.repository and p.dimension = 'monitoring'
          and p.first_day <= d.day and (p.ends is null or p.ends > d.day)
    ) as mode on true
    left join state_codes as sc on sc.name = split_part(status.outcome, ':', 1)
    left join verdict_codes as vc on vc.name = split_part(status.outcome, ':', 2)
    left join mode_codes as mc on mc.name = mode.outcome
    left join repository_states as rs
      on rs.state = sc.code
     and coalesce(rs.verdict, -1) = coalesce(vc.code, -1)
     and coalesce(rs.monitoring, -1) = coalesce(mc.code, -1)
     and rs.unmet = exists (
         select 1 from repository_spans as p
         where p.repository = d.repository and p.dimension = 'rule_set'
           and p.outcome in ('failing', 'outdated', 'missing')
           and p.first_day <= d.day and (p.ends is null or p.ends > d.day))
), state_changes as (
    select s.platform, s.host, s.owner, 'state' as dimension, d.name as outcome, d.day, 1 as change
    from derived as d
    join scoped as s on s.repository = d.repository
    where d.name is not null and d.name is distinct from d.previous
    union all
    select s.platform, s.host, s.owner, 'state', d.previous, d.day, -1
    from derived as d
    join scoped as s on s.repository = d.repository
    where d.previous is not null and d.name is distinct from d.previous
), ignored_overlaps as (
    -- For a scope that is a set of repositories, the days on which a Rule Set span of a repository
    -- and a span of its monitoring mode `ignored` overlap.
    select r.repository, r.outcome, greatest(r.first_day, i.first_day) as first_day,
           case
               when r.ends is null then i.ends
               when i.ends is null then r.ends
               else least(r.ends, i.ends)
           end as ends
    from repository_spans as r
    join repository_spans as i
      on i.repository = r.repository and i.dimension = 'monitoring' and i.outcome = 'ignored'
    where r.dimension = 'rule_set'
      and (i.ends is null or i.ends > r.first_day)
      and (r.ends is null or r.ends > i.first_day)
), ignored_changes as (
    -- A Rule Set of a repository counts in no outcome on the days on which the monitoring of the
    -- repository is `ignored` (why:DEC-0032): each overlap takes the count back on its first day
    -- and returns it on the day it ends. The monitoring spans of a repository follow each other,
    -- so the overlaps of one Rule Set span do not overlap.
    select s.platform, s.host, s.owner, 'rule_set' as dimension, o.outcome, o.first_day as day,
           -1 as change
    from ignored_overlaps as o
    join scoped as s on s.repository = o.repository
    union all
    select s.platform, s.host, s.owner, 'rule_set', o.outcome, o.ends, 1
    from ignored_overlaps as o
    join scoped as s on s.repository = o.repository
    where o.ends is not null and o.ends <= $8::date
)