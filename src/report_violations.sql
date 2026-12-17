-- Requires the CTEs of `report_scope.sql`. The failing intervals of each counted Rule Set of the
-- repositories in scope that intersect the period, newest first. An interval ends where the next
-- one of its Rule Set begins and is open while none has. One that begins with the history of its
-- repository may have begun before.
history as (
    select s.repository,
           (select min(h.valid_from) from repository_state_intervals as h
            where h.repository = s.repository) as began
    from scoped as s
), intervals as (
    select i.id, i.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome,
           i.valid_from,
           lead(i.valid_from) over (
               partition by i.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id
               order by i.valid_from, i.id) as valid_until
    from scoped as s
    join repository_state_intervals as i on i.repository = s.repository
    where i.dimension = 'rule_set'
      and i.valid_from <= now()
      and ($3 in ('owner', 'repository')
           or (i.rule_set_source, i.rule_set_path, i.rule_set_id) in (select * from scoped_sets))
)
select i.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id,
       to_char(i.valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as start,
       to_char(i.valid_until at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as "end",
       i.valid_from = h.began as history_start
from intervals as i
join history as h on h.repository = i.repository
where i.outcome = 'failing'
  and i.valid_from < (select ends from period)
  and (i.valid_until is null or i.valid_until > (select starts from period))
order by i.valid_from desc, i.id desc
