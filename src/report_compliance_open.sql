-- Requires `repository_day_codes.sql`, and `report_compliance_counted.sql` follows. The end-of-day
-- state of the repositories $1 on each day from $3 to $4 after the day $7 up to today, from their
-- rows of the last closed day $5 adjusted by every series with an entry begun after $5 ended at $6
-- and by the end of that day, for today by now. $7 is $5, or yesterday when $5 has not ended yet in
-- the present time zone. Each changed series replaces the status and the monitoring mode,
-- and moves a Rule Set from the outcome it had at the end of $5 to its newest one.
closed_end as (
    select $6::timestamptz as at
), open_days as (
    select d::date as day,
           least((d::date + 1 - interval '1 microsecond')::timestamptz + interval '1 microsecond',
                 now()) as ends
    from generate_series(greatest($7::date + 1, $3::date)::timestamp, $4::date::timestamp,
                         interval '1 day') as d
    where d::date <= now()::date
), changes as (
    select i.repository_id, i.dimension, coalesce(i.rule_set_source, '') as source,
           coalesce(i.rule_set_path, '') as path, coalesce(i.rule_set_id, '') as id, i.outcome,
           i.valid_from as at, i.id as sequence
    from repository_state_intervals as i
    where i.repository_id = any($1::bigint[])
      and i.valid_from >= (select at from closed_end)
      and i.valid_from <= now()
      and exists (select 1 from open_days)
    union all
    select e.repository_id, 'monitoring', '', '', '', e.mode, e.occurred_at, e.id
    from repository_monitoring_events as e
    where e.repository_id = any($1::bigint[])
      and e.occurred_at >= (select at from closed_end)
      and exists (select 1 from open_days)
), series as (
    select distinct repository_id, dimension, source, path, id from changes
), ended as (
    select s.repository_id, s.source, s.path, s.id, (
        select i.outcome
        from repository_state_intervals as i
        where i.repository_id = s.repository_id and i.dimension = 'rule_set'
          and coalesce(i.rule_set_source, '') = s.source
          and coalesce(i.rule_set_path, '') = s.path
          and coalesce(i.rule_set_id, '') = s.id
          and i.valid_from < (select at from closed_end)
        order by i.valid_from desc, i.id desc
        limit 1
    ) as outcome
    from series as s
    where s.dimension = 'rule_set'
), current as (
    select s.repository_id, s.dimension, s.source, s.path, s.id, d.day, newest.outcome
    from series as s
    cross join open_days as d
    cross join lateral (
        select c.outcome
        from changes as c
        where (c.repository_id, c.dimension, c.source, c.path, c.id)
              = (s.repository_id, s.dimension, s.source, s.path, s.id)
          and c.at < d.ends
        order by c.at desc, c.sequence desc
        limit 1
    ) as newest
), base as (
    select k.*
    from repository_days as k
    where k.repository_id = any($1::bigint[]) and k.day = $5::date and exists (select 1 from open_days)
), adjusted as (
    select r.repository_id, d.day,
           case when status.repository_id is null then k.state else sc.code end as state,
           case when status.repository_id is null then k.verdict else vc.code end as verdict,
           case when mode.repository_id is null then k.monitoring else mc.code end as monitoring,
           coalesce(k.met, 0) + coalesce(moved.met, 0) as met,
           coalesce(k.failing, 0) + coalesce(moved.failing, 0) as failing,
           coalesce(k.outdated, 0) + coalesce(moved.outdated, 0) as outdated,
           coalesce(k.missing, 0) + coalesce(moved.missing, 0) as missing,
           coalesce(k.no_evidence, 0) + coalesce(moved.no_evidence, 0) as no_evidence,
           coalesce(k.waived, 0) + coalesce(moved.waived, 0) as waived
    from (select repository_id from base union select repository_id from series) as r
    cross join open_days as d
    left join base as k on k.repository_id = r.repository_id
    left join current as status
      on (status.repository_id, status.dimension, status.day) = (r.repository_id, 'status', d.day)
    left join state_codes as sc on sc.name = split_part(status.outcome, ':', 1)
    left join verdict_codes as vc on vc.name = split_part(status.outcome, ':', 2)
    left join current as mode
      on (mode.repository_id, mode.dimension, mode.day) = (r.repository_id, 'monitoring', d.day)
    left join mode_codes as mc on mc.name = mode.outcome
    left join lateral (
        select sum((c.outcome = 'met')::int - (e.outcome is not distinct from 'met')::int) as met,
               sum((c.outcome = 'failing')::int - (e.outcome is not distinct from 'failing')::int)
                   as failing,
               sum((c.outcome = 'outdated')::int - (e.outcome is not distinct from 'outdated')::int)
                   as outdated,
               sum((c.outcome = 'missing')::int - (e.outcome is not distinct from 'missing')::int)
                   as missing,
               sum((c.outcome = 'no_evidence')::int
                   - (e.outcome is not distinct from 'no_evidence')::int) as no_evidence,
               sum((c.outcome = 'waived')::int - (e.outcome is not distinct from 'waived')::int)
                   as waived
        from current as c
        join ended as e on (e.repository_id, e.source, e.path, e.id)
                           = (c.repository_id, c.source, c.path, c.id)
        where c.repository_id = r.repository_id and c.dimension = 'rule_set' and c.day = d.day
    ) as moved on true
), states as (
    select repository_id, day, state, verdict, monitoring, met, failing, outdated, missing,
           no_evidence, waived
    from adjusted
)