-- Requires the CTEs of `report_scope.sql`. The commits of the repositories in scope first pushed
-- within the period, counted per UTC day of their first push (`point` null), and per day and
-- execution point those with runs, with more than one run, and their runs and runs not passed.
pushed as materialized (
    select c.repository, c.commit_sha, (c.first_push_at at time zone 'utc')::date as day
    from commit_summaries as c
    where c.repository in (select repository from scoped)
      and c.first_push_at >= (select starts from period)
      and c.first_push_at < (select ends from period)
)
select day, null::text as point, count(*) as commits, 0::bigint as repeated, 0::bigint as runs,
       0::bigint as runs_not_passed
from pushed
group by day
union all
select p.day, r.execution_point, count(*) filter (where r.runs > 0),
       count(*) filter (where r.runs > 1), sum(r.runs)::bigint, sum(r.runs_not_passed)::bigint
from pushed as p
join commit_summary_runs as r on (r.repository, r.commit_sha) = (p.repository, p.commit_sha)
group by p.day, r.execution_point
having sum(r.runs) > 0
order by 1, 2 nulls first
