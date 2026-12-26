-- The end-of-day rows of the repositories $1 for the days $2, or the start of their history, to $3, which have all ended, from
-- their state intervals and monitoring events. Every interval begun before the end of a day that
-- has ended had begun when it was written, or is a forecast whose time has come, which no later
-- write deletes. An entry of a series holds
-- from its start until the next entry of its series begins. At the end of a day the entry that
-- holds is the newest one begun before the next midnight, as the compliance report counts it,
-- so that an entry replaced on the day it began counts on no day; `seen` marks the outcomes and
-- modes that held at any moment of the day. A repository has a row for each day from the first day
-- of its first entry. $4 is when the last closed day ended, or null: it lies before the start of $2
-- when that day was closed in a time zone further east, and what held only in between is marked as
-- seen on $2. A row written before is kept as it is. Requires `repository_day_codes.sql`.
series as (
    select i.repository_id, i.dimension, i.outcome, i.valid_from,
           lead(i.valid_from) over (
               partition by i.repository_id, i.dimension, coalesce(i.rule_set_source, ''),
                            coalesce(i.rule_set_path, ''), coalesce(i.rule_set_id, '')
               order by i.valid_from, i.id) as valid_until
    from repository_state_intervals as i
    where i.repository_id = any($1::bigint[])
      and i.valid_from < ($3::date + 1 - interval '1 microsecond')::timestamptz
                         + interval '1 microsecond'
    union all
    select e.repository_id, 'monitoring', e.mode, e.occurred_at,
           lead(e.occurred_at) over (partition by e.repository_id order by e.occurred_at, e.id)
    from repository_monitoring_events as e
    where e.repository_id = any($1::bigint[])
      and e.occurred_at < ($3::date + 1 - interval '1 microsecond')::timestamptz
                         + interval '1 microsecond'
), held as (
    select s.repository_id, held.day::date as day, s.dimension, s.outcome,
           s.valid_until is null or s.valid_until::date > held.day::date
               as at_end
    from series as s
    cross join lateral generate_series(
        greatest(s.valid_from::date, $2::date)::timestamp,
        greatest(least($3::date, coalesce((s.valid_until - interval '1 microsecond')::date,
                                          $3::date)),
                 case when s.valid_until > $4::timestamptz then $2::date end)::timestamp,
        interval '1 day') as held(day)
    where s.valid_until is null or s.valid_until > s.valid_from
)
insert into repository_days
    (repository_id, day, state, verdict, monitoring, met, failing, outdated, missing, no_evidence,
     waived, seen)
select repository_id, day,
       max(sc.code) filter (where dimension = 'status' and at_end),
       max(vc.code) filter (where dimension = 'status' and at_end),
       max(mc.code) filter (where dimension = 'monitoring' and at_end),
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
left join state_codes as sc
  on dimension = 'status' and sc.name = split_part(outcome, ':', 1)
left join verdict_codes as vc
  on dimension = 'status' and vc.name = split_part(outcome, ':', 2)
left join mode_codes as mc on dimension = 'monitoring' and mc.name = outcome
group by repository_id, day
on conflict (repository_id, day) do nothing
