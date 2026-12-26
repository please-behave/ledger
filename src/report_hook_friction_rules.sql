-- Requires the CTEs of `report_scope.sql`. The rule versions with the most FAIL or ERROR results in
-- the runs not passed that resolve to a commit of the repositories in scope first pushed within
-- the period, through a link of a push record under the newest-link rule of the commit summaries
-- (REQ-0128), per execution point, with the commits they held up and their number. Only the first
-- `$17` are returned.
pushed as materialized (
    select c.repository_id, c.commit_sha
    from commit_summaries as c
    where c.repository_id in (select repository_id from scoped)
      and c.first_push_at >= (select starts from period)
      and c.first_push_at < (select ends from period)
      and exists (select 1 from commit_summary_runs as r
                  where (r.repository_id, r.commit_sha) = (c.repository_id, c.commit_sha)
                    and r.runs_not_passed > 0)
), failed as (
    select p.commit_sha, point.execution_point, coalesce(f.rule_source, '') as rule_source,
           coalesce(f.rule_path, '') as rule_path,
           coalesce(f.rule_local_id, f.rule_id) as rule_local_id,
           coalesce(f.rule_version, '') as rule_version, p.repository_id
    from pushed as p
    join commit_links as l
      on (l.repository_id, l.commit_sha) = (p.repository_id, p.commit_sha) and l.push_id is not null
    join attestations as a
      on a.run_id = l.run_id and a.repository_id = l.repository_id and a.sender = l.sender
    join attestation_results as f on f.attestation_id = a.id
    cross join lateral (
        select distinct execution_point
        from unnest(a.execution_points) as points(execution_point)
        where execution_point <> ''
    ) as point
    where a.overall <> 'PASS'
      and f.status in ('FAIL', 'ERROR')
      and coalesce(f.rule_local_id, f.rule_id) <> ''
      and l.id = (select max(newest.id) from commit_links as newest
                  where newest.run_id = a.run_id
                    and newest.repository_id = a.repository_id
                    and newest.sender = a.sender)
), ranked as (
    select rule_source, rule_path, rule_local_id, rule_version, execution_point,
           count(*) as runs_not_passed, count(distinct (repository_id, commit_sha)) as commits,
           count(*) over () as total,
           row_number() over (
               order by count(*) desc, count(distinct (repository_id, commit_sha)) desc,
                        rule_source collate "C", rule_path collate "C",
                        rule_local_id collate "C", rule_version collate "C",
                        execution_point collate "C") as rank
    from failed
    group by 1, 2, 3, 4, 5
)
select rule_source, rule_path, rule_local_id, rule_version, execution_point, runs_not_passed,
       commits, total
from ranked
where rank <= $17
order by rank
