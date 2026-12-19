-- Requires the CTEs of `report_scope.sql`. The state of a day is the one at its end: the newest
-- interval that has begun by then. Each interval of the status, of a counted Rule Set and of the
-- monitoring mode counts on the days from the day it begins up to the day the next one of its
-- series begins, so that an interval replaced on the day it began counts on no day. The statement
-- returns per owner and series the change of the count on each day at which it changes, instead
-- of a row per day and interval, and the number of repositories per owner.
intervals as (
    select s.platform, s.host, s.owner, i.dimension, i.outcome,
           (i.valid_from at time zone 'utc')::date as starts,
           (lead(i.valid_from) over (
                partition by i.repository, i.dimension, coalesce(i.rule_set_source, ''),
                             coalesce(i.rule_set_path, ''), coalesce(i.rule_set_id, '')
                order by i.valid_from, i.id) at time zone 'utc')::date as ends
    from scoped as s
    join repository_state_intervals as i on i.repository = s.repository
    where i.valid_from <= now()
      and i.valid_from < (select ends from period)
      and (i.dimension = 'status'
           or $3 in ('selection', 'repository')
           or (i.rule_set_source, i.rule_set_path, i.rule_set_id) in (select * from scoped_sets))
    union all
    select s.platform, s.host, s.owner, 'monitoring', e.mode,
           (e.occurred_at at time zone 'utc')::date,
           (lead(e.occurred_at) over (
                partition by e.repository order by e.occurred_at, e.id) at time zone 'utc')::date
    from scoped as s
    join repository_monitoring_events as e on e.repository = s.repository
    where e.occurred_at < (select ends from period)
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
)
select platform, host, owner, dimension, outcome, day, sum(change)::bigint as change
from changes
group by platform, host, owner, dimension, outcome, day
union all
select platform, host, owner, 'repositories', '', $7::date, count(*)
from scoped
group by platform, host, owner
