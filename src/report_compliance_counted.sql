-- Requires `repository_day_codes.sql` and the CTE `states` of end-of-day codes per repository and
-- day. Per index $2 of the owner of each repository $1 and day, the number of repositories with
-- each status, verdict, monitoring mode and state, and the sums of the Rule Set outcomes of the
-- repositories whose monitoring is not `ignored` at the end of the day (why:DEC-0064). The rows
-- are grouped by owner, day and one key of their codes, which `keyed` computes alike for the
-- states, so that the planner hashes the few groups instead of sorting the rows, and only the
-- groups are named.
-- `offset 0` keeps the owners of the repositories a subquery: inlined, the planner sorts the
-- end-of-day rows for a merge join, which takes about twice as long for every visible repository.
owners as (
    select repository_id, owner from unnest($1::bigint[], $2::integer[]) as u (repository_id, owner) offset 0
), keyed as (
    select ((state * 4 + coalesce(verdict, -1) + 5) * 3 + coalesce(monitoring, -1) + 1) * 2
           + unmet::integer as key, name
    from repository_states
), grouped as (
    select o.owner, s.day,
           ((coalesce(s.state, -1) * 4 + coalesce(s.verdict, -1) + 5) * 3
            + coalesce(s.monitoring, -1) + 1) * 2
           + (s.failing + s.outdated + s.missing > 0)::integer as key,
           min(s.state) as state, min(s.verdict) as verdict, min(s.monitoring) as monitoring,
           count(*) as repositories, sum(s.met) as met, sum(s.failing) as failing,
           sum(s.outdated) as outdated, sum(s.missing) as missing,
           sum(s.no_evidence) as no_evidence, sum(s.waived) as waived
    from states as s
    join owners as o on o.repository_id = s.repository_id
    group by 1, 2, 3
)
select g.owner, g.day,
       coalesce(sum(g.repositories) filter (
           where g.state = (select code from state_codes where name = 'never_integrated')
       ), 0)::bigint as never_integrated,
       coalesce(sum(g.repositories) filter (
           where g.state = (select code from state_codes where name = 'unknown')
       ), 0)::bigint as unknown,
       coalesce(sum(g.repositories) filter (
           where g.state = (select code from state_codes where name = 'current')
       ), 0)::bigint as current,
       coalesce(sum(g.repositories) filter (
           where g.state = (select code from state_codes where name = 'pending')
       ), 0)::bigint as pending,
       coalesce(sum(g.repositories) filter (
           where g.state = (select code from state_codes where name = 'overdue')
       ), 0)::bigint as overdue,
       coalesce(sum(g.repositories) filter (
           where g.verdict = (select code from verdict_codes where name = 'PASS')
       ), 0)::bigint as pass,
       coalesce(sum(g.repositories) filter (
           where g.verdict = (select code from verdict_codes where name = 'FAIL')
       ), 0)::bigint as fail,
       coalesce(sum(g.repositories) filter (
           where g.verdict = (select code from verdict_codes where name = 'ERROR')
       ), 0)::bigint as error,
       coalesce(sum(g.repositories) filter (
           where g.monitoring = (select code from mode_codes where name = 'lenient')
       ), 0)::bigint as lenient,
       coalesce(sum(g.repositories) filter (
           where g.monitoring = (select code from mode_codes where name = 'ignored')
       ), 0)::bigint as ignored,
       coalesce(sum(g.repositories) filter (where k.name = 'in_order'), 0)::bigint
           as in_order,
       coalesce(sum(g.repositories) filter (where k.name = 'to_fix'), 0)::bigint
           as to_fix,
       coalesce(sum(g.repositories) filter (where k.name = 'not_checked'), 0)::bigint
           as not_checked,
       coalesce(sum(g.repositories) filter (where k.name = 'exempt'), 0)::bigint
           as exempt,
       coalesce(sum(g.met) filter (where counted), 0)::bigint as met,
       coalesce(sum(g.failing) filter (where counted), 0)::bigint as failing,
       coalesce(sum(g.outdated) filter (where counted), 0)::bigint as outdated,
       coalesce(sum(g.missing) filter (where counted), 0)::bigint as missing,
       coalesce(sum(g.no_evidence) filter (where counted), 0)::bigint as no_evidence,
       coalesce(sum(g.waived) filter (where counted), 0)::bigint as waived
from grouped as g
cross join lateral (
    select g.monitoring is distinct from (select code from mode_codes where name = 'ignored')
        as counted
) as c
left join keyed as k on k.key = g.key
group by g.owner, g.day
