-- Requires the CTEs of `report_scope.sql`. The releases of the repositories of the scope received
-- within the period, newest first, at most $17 of them, each with the number of all of them.
listed as (
    select s.repository_id, s.repository, r.version, r.commit_sha, r.sender, r.auth_method, r.received_at
    from release_facts as r
    join scoped as s using (repository_id)
    where r.received_at >= (select starts from period)
      and r.received_at < (select ends from period)
)
select repository_id, repository, version, commit_sha as commit, sender, auth_method,
       to_char(received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as received_at,
       received_at::date as day, count(*) over () as total
from listed
order by listed.received_at desc, repository desc, version desc
limit $17
