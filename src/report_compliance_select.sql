-- Requires the CTEs of `report_compliance.sql`. Per owner and series the change of the count on
-- each day at which it changes, and the number of repositories per owner.
all_changes as (
    select * from changes
    union all
    select * from state_changes
    union all
    select * from ignored_changes
)
select platform, host, owner, dimension, outcome, day, sum(change)::bigint as change
from all_changes
group by platform, host, owner, dimension, outcome, day
union all
select platform, host, owner, 'repositories', '', $7::date, count(*)
from scoped
group by platform, host, owner
