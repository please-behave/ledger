-- Requires the CTEs of `report_scope.sql`. The entries of the series of the repositories in scope
-- that a report over the period needs, read with bounded probes so that its cost follows the
-- period and not the age of the history. A series is the status of a repository, one of its Rule
-- Sets or its monitoring events. Per series these are the newest entry that began before the
-- period, the entries that begin within it and the first that begins after it: an entry that
-- intersects the period ends where the next one of its series begins, which is one of them. Each
-- entry carries the start and outcome of the next one, `valid_until` and `next_outcome`, taken
-- within its series so that no report sorts all series at once. Only state intervals that have
-- begun count.
rule_sets as (
    select found.repository_id, found.rule_set_source, found.rule_set_path, found.rule_set_id
    from (
        -- A skip scan over `repository_state_intervals_dimension_idx`: one probe per Rule Set of
        -- a repository instead of a read of all its intervals. A Rule Set scope names its one.
        with recursive found as (
            select s.repository_id, first.rule_set_source, first.rule_set_path, first.rule_set_id
            from scoped as s
            cross join lateral (
                select coalesce(i.rule_set_source, '') as rule_set_source,
                       coalesce(i.rule_set_path, '') as rule_set_path,
                       coalesce(i.rule_set_id, '') as rule_set_id
                from repository_state_intervals as i
                where i.repository_id = s.repository_id and i.dimension = 'rule_set'
                order by coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                         coalesce(i.rule_set_id, '')
                limit 1
            ) as first
            where $3 <> 'rule_set'
            union all
            select f.repository_id, next.rule_set_source, next.rule_set_path, next.rule_set_id
            from found as f
            cross join lateral (
                select coalesce(i.rule_set_source, '') as rule_set_source,
                       coalesce(i.rule_set_path, '') as rule_set_path,
                       coalesce(i.rule_set_id, '') as rule_set_id
                from repository_state_intervals as i
                where i.repository_id = f.repository_id and i.dimension = 'rule_set'
                  and (coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                       coalesce(i.rule_set_id, ''))
                      > (f.rule_set_source, f.rule_set_path, f.rule_set_id)
                order by coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                         coalesce(i.rule_set_id, '')
                limit 1
            ) as next
        )
        select repository_id, rule_set_source, rule_set_path, rule_set_id from found
    ) as found
    where $3 in ('selection', 'repository')
       or (found.rule_set_source, found.rule_set_path, found.rule_set_id)
          in (select * from scoped_sets)
    union all
    select repository_id, $4, $5, $6 from scoped where $3 = 'rule_set'
), status_intervals as (
    select s.platform, s.host, s.owner, s.repository_id, 'status' as dimension,
           null::text as rule_set_source, null::text as rule_set_path, null::text as rule_set_id,
           i.id, i.outcome, i.valid_from, i.valid_until, i.next_outcome
    from scoped as s
    cross join lateral (
        select id, outcome, valid_from,
               lead(valid_from) over following as valid_until,
               lead(outcome) over following as next_outcome
        from (
            (select id, outcome, valid_from
             from repository_state_intervals
             where repository_id = s.repository_id and dimension = 'status'
               and valid_from <= now() and valid_from < (select starts from period)
             order by valid_from desc, id desc
             limit 1)
            union all
            select id, outcome, valid_from
            from repository_state_intervals
            where repository_id = s.repository_id and dimension = 'status'
              and valid_from <= now() and valid_from >= (select starts from period)
              and valid_from < (select ends from period)
            union all
            (select id, outcome, valid_from
             from repository_state_intervals
             where repository_id = s.repository_id and dimension = 'status'
               and valid_from <= now() and valid_from >= (select ends from period)
             order by valid_from, id
             limit 1)
        ) as series
        window following as (order by valid_from, id)
    ) as i
), rule_set_intervals as (
    select s.platform, s.host, s.owner, s.repository_id, 'rule_set' as dimension,
           r.rule_set_source, r.rule_set_path, r.rule_set_id, i.id, i.outcome, i.valid_from,
           i.valid_until, i.next_outcome
    from scoped as s
    join rule_sets as r on r.repository_id = s.repository_id
    cross join lateral (
        select id, outcome, valid_from,
               lead(valid_from) over following as valid_until,
               lead(outcome) over following as next_outcome
        from (
            (select id, outcome, valid_from
             from repository_state_intervals
             where repository_id = s.repository_id and dimension = 'rule_set'
               and coalesce(rule_set_source, '') = r.rule_set_source
               and coalesce(rule_set_path, '') = r.rule_set_path
               and coalesce(rule_set_id, '') = r.rule_set_id
               and valid_from <= now() and valid_from < (select starts from period)
             order by valid_from desc, id desc
             limit 1)
            union all
            select id, outcome, valid_from
            from repository_state_intervals
            where repository_id = s.repository_id and dimension = 'rule_set'
              and coalesce(rule_set_source, '') = r.rule_set_source
              and coalesce(rule_set_path, '') = r.rule_set_path
              and coalesce(rule_set_id, '') = r.rule_set_id
              and valid_from <= now() and valid_from >= (select starts from period)
              and valid_from < (select ends from period)
            union all
            (select id, outcome, valid_from
             from repository_state_intervals
             where repository_id = s.repository_id and dimension = 'rule_set'
               and coalesce(rule_set_source, '') = r.rule_set_source
               and coalesce(rule_set_path, '') = r.rule_set_path
               and coalesce(rule_set_id, '') = r.rule_set_id
               and valid_from <= now() and valid_from >= (select ends from period)
             order by valid_from, id
             limit 1)
        ) as series
        window following as (order by valid_from, id)
    ) as i
), monitoring_events as (
    select s.platform, s.host, s.owner, e.*
    from scoped as s
    cross join lateral (
        select id, repository_id, event, mode, note, actor_id, actor_name, occurred_at,
               lead(occurred_at) over following as valid_until
        from (
            (select id, repository_id, event, mode, note, actor_id, actor_name, occurred_at
             from repository_monitoring_events
             where repository_id = s.repository_id
               and occurred_at < (select starts from period)
             order by occurred_at desc, id desc
             limit 1)
            union all
            select id, repository_id, event, mode, note, actor_id, actor_name, occurred_at
            from repository_monitoring_events
            where repository_id = s.repository_id
              and occurred_at >= (select starts from period)
              and occurred_at < (select ends from period)
            union all
            (select id, repository_id, event, mode, note, actor_id, actor_name, occurred_at
             from repository_monitoring_events
             where repository_id = s.repository_id
               and occurred_at >= (select ends from period)
             order by occurred_at, id
             limit 1)
        ) as series
        window following as (order by occurred_at, id)
    ) as e
)
