-- Requires the CTEs of `report_scope.sql`. The state of a day is the one at its end: the newest
-- interval that has begun by then. Each interval of the status, of a counted Rule Set and of the
-- monitoring mode counts on the days from the day it begins up to the day the next one of its
-- series begins, so that an interval replaced on the day it began counts on no day. The statement
-- returns per owner and series the change of the count on each day at which it changes, instead
-- of a row per day and interval, and the number of repositories per owner. For a scope that is a
-- set of repositories, a Rule Set counts on no day at whose end its repository was ignored; this
-- statement counts the Rule Sets day by day to state that rule independently of the overlaps the
-- report computes.
intervals as (
    select s.platform, s.host, s.owner, s.repository_id, i.dimension, i.outcome,
           (i.valid_from at time zone 'utc')::date as starts,
           (lead(i.valid_from) over (
                partition by i.repository_id, i.dimension, coalesce(i.rule_set_source, ''),
                             coalesce(i.rule_set_path, ''), coalesce(i.rule_set_id, '')
                order by i.valid_from, i.id) at time zone 'utc')::date as ends
    from scoped as s
    join repository_state_intervals as i on i.repository_id = s.repository_id
    where i.valid_from <= now()
      and i.valid_from < (select ends from period)
      and (i.dimension = 'status'
           or $3 in ('selection', 'repository')
           or (i.rule_set_source, i.rule_set_path, i.rule_set_id) in (select * from scoped_sets))
    union all
    select s.platform, s.host, s.owner, s.repository_id, 'monitoring', e.mode,
           (e.occurred_at at time zone 'utc')::date,
           (lead(e.occurred_at) over (
                partition by e.repository_id order by e.occurred_at, e.id) at time zone 'utc')::date
    from scoped as s
    join repository_monitoring_events as e on e.repository_id = s.repository_id
    where e.occurred_at < (select ends from period)
), spans as (
    select platform, host, owner, repository_id, dimension, outcome,
           greatest(starts, $7::date) as first_day, ends
    from intervals
    where outcome is not null
      and outcome <> 'not_required'
      and (ends is null or (ends > starts and ends > $7::date))
), rule_set_days as (
    select r.platform, r.host, r.owner, r.outcome, d::date as day, count(*) as repositories
    from spans as r
    cross join generate_series(r.first_day, least(coalesce(r.ends - 1, $8::date), $8::date),
                               interval '1 day') as d
    where r.dimension = 'rule_set'
      and not ($3 in ('selection', 'repository') and exists (
          select 1 from spans as m
          where m.repository_id = r.repository_id and m.dimension = 'monitoring'
            and m.outcome = 'ignored'
            and m.first_day <= d::date and (m.ends is null or m.ends > d::date)))
    group by 1, 2, 3, 4, 5
), changes as (
    select platform, host, owner, dimension, outcome, first_day as day, 1 as change
    from spans where dimension <> 'rule_set'
    union all
    select platform, host, owner, dimension, outcome, ends, -1
    from spans where dimension <> 'rule_set' and ends <= $8::date
    union all
    select platform, host, owner, 'rule_set', outcome, day, repositories from rule_set_days
    union all
    select platform, host, owner, 'rule_set', outcome, day + 1, -repositories
    from rule_set_days where day < $8::date
)
select platform, host, owner, dimension, outcome, day, sum(change)::bigint as change
from changes
group by platform, host, owner, dimension, outcome, day
union all
select platform, host, owner, 'repositories', '', $7::date, count(*)
from scoped
group by platform, host, owner
