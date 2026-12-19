-- Requires `repository_day_codes.sql` and the CTE `states` of end-of-day codes per repository and
-- day. Per index $2 of the owner of each repository $1 and day, the number of repositories with
-- each status, verdict and monitoring mode, and the sums of the Rule Set outcomes. Counting the codes
-- per owner and day keeps the aggregation small enough to hash. `offset 0` keeps the owners of the
-- repositories a subquery: inlined, the planner sorts the end-of-day rows for a merge join, which
-- takes about twice as long for every visible repository.
owners as (
    select repository, owner from unnest($1::text[], $2::integer[]) as u (repository, owner) offset 0
)
select o.owner, s.day,
       count(*) filter (where s.state = (select code from state_codes where name = 'never_integrated'))
           as never_integrated,
       count(*) filter (where s.state = (select code from state_codes where name = 'unknown'))
           as unknown,
       count(*) filter (where s.state = (select code from state_codes where name = 'current'))
           as current,
       count(*) filter (where s.state = (select code from state_codes where name = 'pending'))
           as pending,
       count(*) filter (where s.state = (select code from state_codes where name = 'overdue'))
           as overdue,
       count(*) filter (where s.verdict = (select code from verdict_codes where name = 'PASS'))
           as pass,
       count(*) filter (where s.verdict = (select code from verdict_codes where name = 'FAIL'))
           as fail,
       count(*) filter (where s.verdict = (select code from verdict_codes where name = 'ERROR'))
           as error,
       count(*) filter (where s.monitoring = (select code from mode_codes where name = 'lenient'))
           as lenient,
       count(*) filter (where s.monitoring = (select code from mode_codes where name = 'ignored'))
           as ignored,
       sum(s.met)::bigint as met, sum(s.failing)::bigint as failing,
       sum(s.outdated)::bigint as outdated, sum(s.missing)::bigint as missing,
       sum(s.no_evidence)::bigint as no_evidence, sum(s.waived)::bigint as waived
from states as s
join owners as o on o.repository = s.repository
group by o.owner, s.day
