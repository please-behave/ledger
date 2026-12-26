-- Requires the CTEs of `report_scope.sql`. The commits of the repositories in scope first checked
-- within the period, and whether runs resolve to them through a push record's link (REQ-0128),
-- counted per day of the first check (`kind` 'day'), per repository and per repository,
-- sender and agent of the check attestation that first reported the commit. The repositories and
-- senders are ranked from the lowest share of covered commits, then by most commits, with their
-- number; only the first `$17` of each are returned.
checked as materialized (
    select s.repository_id, s.repository, c.first_check_at::date as day, first.sender,
           first.agent,
           exists (select 1 from commit_summary_runs as r
                   where (r.repository_id, r.commit_sha) = (c.repository_id, c.commit_sha)
                     and r.runs > 0) as covered
    from commit_summaries as c
    join scoped as s using (repository_id)
    cross join lateral (
        select a.sender, a.agent
        from attestations as a
        where (a.repository_id, a.commit_sha) = (c.repository_id, c.commit_sha)
          and a.execution_points @> array['check']
        order by a.received_at, a.id
        limit 1
    ) as first
    where c.first_check_at >= (select starts from period)
      and c.first_check_at < (select ends from period)
), groups as (
    select 'day' as kind, day, null::text as repository, null::text as sender,
           null::text as agent, count(*) as commits, count(*) filter (where covered) as covered
    from checked
    group by day
    union all
    select 'repository', null, repository, null, null, count(*), count(*) filter (where covered)
    from checked
    group by repository_id, repository
    union all
    select 'sender', null, repository, sender, agent, count(*), count(*) filter (where covered)
    from checked
    group by repository_id, repository, sender, agent
), ranked as (
    select groups.*,
           count(*) over (partition by kind) as total,
           row_number() over (
               partition by kind
               order by day, covered::float8 / commits, commits desc, repository collate "C",
                        sender collate "C", agent collate "C" nulls first) as rank
    from groups
)
select kind, day, repository, sender, agent, commits, covered, total
from ranked
where kind = 'day' or rank <= $17
order by kind, rank
