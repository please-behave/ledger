-- Requires the CTEs of `report_scope.sql` and `report_series.sql`. The failing intervals of each
-- counted Rule Set of the repositories in scope that intersect the period, newest first, with
-- `$17` = 'unmet' those of every outcome that leaves the Rule Set unmet, or with `$17` = 'all'
-- the intervals of every outcome but `not_required`, with the outcome that follows
-- each. An interval ends where the next one of its Rule Set begins and is open while none has. One
-- that begins with the history of its repository may have begun before.
history as (
    select s.repository_id, s.repository,
           (select min(h.valid_from) from repository_state_intervals as h
            where h.repository_id = s.repository_id) as began
    from scoped as s
)
select h.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id,
       to_char(i.valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as start,
       to_char(i.valid_until at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as "end",
       i.outcome, i.next_outcome, i.valid_from = h.began as history_start
from rule_set_intervals as i
join history as h on h.repository_id = i.repository_id
where case $17
          when 'failing' then i.outcome = 'failing'
          when 'unmet' then i.outcome in ('no_evidence', 'missing', 'outdated', 'failing')
          else i.outcome <> 'not_required'
      end
  and i.valid_from < (select ends from period)
  and (i.valid_until is null or i.valid_until > (select starts from period))
order by i.valid_from desc, i.id desc
