-- The end-of-day rows of the repositories $1 for the days $2, or the start of their history, to $3, which have all ended, from
-- their state intervals and monitoring events. Every interval begun before the end of a day that
-- has ended had begun when it was written, or is a forecast whose time has come, which no later
-- write deletes. An entry of a series holds
-- from its start until the next entry of its series begins. At the end of a day the entry that
-- holds is the newest one begun before the next midnight UTC, as the compliance report counts it,
-- so that an entry replaced on the day it began counts on no day; `seen` marks the outcomes and
-- modes that held at any moment of the day. A repository has a row for each day from the first day
-- of its first entry. A row written before is kept as it is.
with series as (
    select i.repository, i.dimension, i.outcome, i.valid_from,
           lead(i.valid_from) over (
               partition by i.repository, i.dimension, coalesce(i.rule_set_source, ''),
                            coalesce(i.rule_set_path, ''), coalesce(i.rule_set_id, '')
               order by i.valid_from, i.id) as valid_until
    from repository_state_intervals as i
    where i.repository = any($1::text[])
      and i.valid_from < ($3::date + 1)::timestamp at time zone 'utc'
    union all
    select e.repository, 'monitoring', e.mode, e.occurred_at,
           lead(e.occurred_at) over (partition by e.repository order by e.occurred_at, e.id)
    from repository_monitoring_events as e
    where e.repository = any($1::text[])
      and e.occurred_at < ($3::date + 1)::timestamp at time zone 'utc'
), held as (
    select s.repository, held.day::date as day, s.dimension, s.outcome,
           s.valid_until is null or (s.valid_until at time zone 'utc')::date > held.day::date
               as at_end
    from series as s
    cross join lateral generate_series(
        greatest((s.valid_from at time zone 'utc')::date, $2::date),
        least($3::date, coalesce(((s.valid_until - interval '1 microsecond') at time zone 'utc')::date,
                                 $3::date)),
        interval '1 day') as held(day)
    where s.valid_until is null or s.valid_until > s.valid_from
)
insert into repository_days
    (repository, day, state, verdict, monitoring, met, failing, outdated, missing, no_evidence,
     waived, seen)
select repository, day,
       max(case split_part(outcome, ':', 1)
               when 'never_integrated' then 0 when 'unknown' then 1 when 'current' then 2
               when 'pending' then 3 when 'overdue' then 4 end)
           filter (where dimension = 'status' and at_end),
       max(case split_part(outcome, ':', 2) when 'PASS' then 0 when 'FAIL' then 1 when 'ERROR' then 2 end)
           filter (where dimension = 'status' and at_end),
       max(case outcome when 'lenient' then 0 when 'ignored' then 1 end)
           filter (where dimension = 'monitoring' and at_end),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'met'),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'failing'),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'outdated'),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'missing'),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'no_evidence'),
       count(*) filter (where dimension = 'rule_set' and at_end and outcome = 'waived'),
       bit_or(case
                  when dimension = 'rule_set' and outcome = 'failing' then 1
                  when dimension = 'rule_set' and outcome = 'waived' then 2
                  when dimension = 'monitoring' and outcome = 'lenient' then 4
                  when dimension = 'monitoring' and outcome = 'ignored' then 8
                  else 0 end)
from held
group by repository, day
on conflict (repository, day) do nothing
