-- Requires the CTEs of `report_point_in_time.sql` and `policy_evaluation.sql`, and `visible`. One row for the
-- repository, none when it is not visible: the policies in force with the classes the repository
-- belonged to, the required Rule Sets with their strictest minimum, waiver and recorded outcome,
-- and the recorded status and monitoring mode, each as at the end of the day. Only intervals and
-- events that have begun count.
recorded as (
    select distinct on (i.dimension, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                        coalesce(i.rule_set_id, ''))
           i.dimension, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome, i.step
    from repository_state_intervals as i
    where i.repository_id = (select repository_id from repositories)
      and i.valid_from < (select at from day_end)
      and i.valid_from <= now()
    order by i.dimension, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
             coalesce(i.rule_set_id, ''), i.valid_from desc, i.id desc
), monitored as (
    select e.event, e.mode, e.note
    from repository_monitoring_events as e
    where e.repository_id = (select repository_id from repositories)
      and e.occurred_at < (select at from day_end)
    order by e.occurred_at desc, e.id desc
    limit 1
), checked as (
    -- The check in force at the end of the day: the newest attestation containing `check` by
    -- receipt time and then identifier, across all commits, as the latest check of the repository
    -- overview selects it now.
    select a.id, a.commit_sha, a.overall, a.received_at
    from attestations as a
    where a.repository_id = (select repository_id from repositories)
      and a.execution_points @> array['check']
      and a.commit_sha is not null
      and a.received_at < (select at from day_end)
    order by a.received_at desc, a.id desc
    limit 1
)
select jsonb_build_object(
    'repositories', 1,
    'history', exists (select 1 from recorded),
    'status', (
        select jsonb_build_object(
            'state', split_part(outcome, ':', 1),
            'verdict', nullif(split_part(outcome, ':', 2), ''),
            'step', step)
        from recorded
        where dimension = 'status'),
    'check', (
        select jsonb_build_object(
            'id', id::text, 'commit', commit_sha, 'overall', overall,
            'received_at',
            to_char(received_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'))
        from checked),
    'monitoring', (
        select jsonb_build_object('mode', mode, 'note', note)
        from monitored
        where event = 'set'),
    'policies', coalesce((
        select jsonb_agg(jsonb_build_object(
                   'source', shown.source, 'path', a.path, 'ref', a.ref, 'version', p.version,
                   'registration', p.id::text, 'commit', p.commit_sha,
                   'registered_at', to_char(p.registered_at at time zone 'utc',
                                            'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
                   'classes', coalesce((
                       select jsonb_agg(distinct m.class_id order by m.class_id)
                       from members as m
                       where m.state_id = a.state_id), '[]'::jsonb))
               order by shown.source, a.path, a.ref, a.state_id)
        from active as a
        join policy_states as p on p.id = a.state_id
        cross join lateral (
            select policy_source_shown(
                p.repository_id, a.source, p.repository_id in (select repository_id from visible)) as source
        ) as shown), '[]'::jsonb),
    'sets', coalesce((
        select jsonb_agg(jsonb_build_object(
                   'set', jsonb_build_object(
                       'source', q.rule_set_source, 'path', q.rule_set_path, 'id', q.rule_set_id),
                   'minimum_version', q.minimum_version,
                   'stage_date', q.stage_date::text,
                   'policy', jsonb_build_object(
                       'source', policy_source_shown(
                           p.repository_id, q.policy_source,
                           p.repository_id in (select repository_id from visible)),
                       'path', q.policy_path, 'ref', q.policy_ref,
                       'version', p.version, 'registration', p.id::text, 'commit', p.commit_sha,
                       'registered_at', to_char(p.registered_at at time zone 'utc',
                                                'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')),
                   'assignment', q.assignment,
                   'waiver', case when q.waiver_expires is null then null else jsonb_build_object(
                       'reason', q.waiver_reason, 'expires', q.waiver_expires::text) end,
                   'outcome', r.outcome)
               order by q.rule_set_source, q.rule_set_path, q.rule_set_id)
        from requirements as q
        join policy_states as p on p.id = q.policy_state
        left join recorded as r
          on r.dimension = 'rule_set'
         and (r.rule_set_source, r.rule_set_path, r.rule_set_id)
             = (q.rule_set_source, q.rule_set_path, q.rule_set_id)), '[]'::jsonb)
)
from repositories
