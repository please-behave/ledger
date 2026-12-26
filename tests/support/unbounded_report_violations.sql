-- Requires the CTEs of `report_scope.sql`. The failing intervals of each counted Rule Set of the
-- repositories in scope that intersect the period, newest first, or with `$17` = 'all' the intervals
-- of every outcome but `not_required`, with the outcome that follows each. An interval ends where
-- the next one of its Rule Set begins and is open while none has. One that begins with the history
-- of its repository may have begun before.
history as (
    select s.repository_id,
           (select min(h.valid_from) from repository_state_intervals as h
            where h.repository_id = s.repository_id) as began
    from scoped as s
), intervals as (
    select i.id, i.repository_id, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome,
           i.valid_from,
           lead(i.valid_from) over rolling as valid_until,
           lead(i.outcome) over rolling as next_outcome
    from scoped as s
    join repository_state_intervals as i on i.repository_id = s.repository_id
    where i.dimension = 'rule_set'
      and i.valid_from <= now()
      and ($3 in ('selection', 'repository')
           or (i.rule_set_source, i.rule_set_path, i.rule_set_id) in (select * from scoped_sets))
    window rolling as (
        partition by i.repository_id, i.rule_set_source, i.rule_set_path, i.rule_set_id
        order by i.valid_from, i.id)
)
select s.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id,
       to_char(i.valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as start,
       to_char(i.valid_until at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as "end",
       i.outcome, i.next_outcome, i.valid_from = h.began as history_start
from intervals as i
join scoped as s on s.repository_id = i.repository_id
join history as h on h.repository_id = i.repository_id
where (i.outcome = 'failing' or ($17 = 'all' and i.outcome <> 'not_required'))
  and i.valid_from < (select ends from period)
  and (i.valid_until is null or i.valid_until > (select starts from period))
order by i.valid_from desc, i.id desc
