-- Requires `repository_day_codes.sql` and the CTE `states` of end-of-day codes of the repositories
-- $1 on the day $3, which equals $4. Each of them with a state on that day, and the state.
select s.repository_id, k.name as state
from states as s
join repository_states as k
  on k.state = s.state
 and k.verdict is not distinct from s.verdict
 and k.monitoring is not distinct from s.monitoring
 and k.unmet = (s.failing + s.outdated + s.missing > 0)
