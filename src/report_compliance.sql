-- Requires the CTEs of `report_scope.sql` and `report_series.sql`. The state of a day is the one at
-- its end: the newest interval that has begun by then. Each interval of the status, of a counted
-- Rule Set and of the monitoring mode counts on the days from the day it begins up to the day the
-- next one of its series begins, so that an interval replaced on the day it began counts on no day.
-- The statement returns per owner and series the change of the count on each day at which it
-- changes, instead of a row per day and interval, and the number of repositories per owner.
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
)
select platform, host, owner, dimension, outcome, day, sum(change)::bigint as change
from changes
group by platform, host, owner, dimension, outcome, day
union all
select platform, host, owner, 'repositories', '', $7::date, count(*)
from scoped
group by platform, host, owner
