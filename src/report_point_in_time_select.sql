-- Requires the CTEs of `report_point_in_time.sql` and `policy_evaluation.sql`. One row for the
-- repository, none when it is not visible: the policies in force with the classes the repository
-- belonged to, the required Rule Sets with their strictest minimum, waiver and recorded outcome,
-- and the recorded status and monitoring mode, each as at the end of the day. Only intervals and
-- events that have begun count.
recorded as (
    select distinct on (i.dimension, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                        coalesce(i.rule_set_id, ''))
           i.dimension, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome, i.step
    from repository_state_intervals as i
    where i.repository = (select repository from repositories)
      and i.valid_from < (select at from day_end)
      and i.valid_from <= now()
    order by i.dimension, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
             coalesce(i.rule_set_id, ''), i.valid_from desc, i.id desc
), monitored as (
    select e.event, e.mode, e.note
    from repository_monitoring_events as e
    where e.repository = (select repository from repositories)
      and e.occurred_at < (select at from day_end)
    order by e.occurred_at desc, e.id desc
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
    'monitoring', (
        select jsonb_build_object('mode', mode, 'note', note)
        from monitored
        where event = 'set'),
    'policies', coalesce((
        select jsonb_agg(jsonb_build_object(
                   'source', a.source, 'path', a.path, 'ref', a.ref, 'version', a.version,
                   'classes', coalesce((
                       select jsonb_agg(distinct m.class_id order by m.class_id)
                       from members as m
                       where (m.source, m.path, m.ref, m.version_key)
                             = (a.source, a.path, a.ref, a.version_key)), '[]'::jsonb))
               order by a.source, a.path, a.ref)
        from active as a), '[]'::jsonb),
    'sets', coalesce((
        select jsonb_agg(jsonb_build_object(
                   'set', jsonb_build_object(
                       'source', q.rule_set_source, 'path', q.rule_set_path, 'id', q.rule_set_id),
                   'minimum_version', q.minimum_version,
                   'stage_date', q.stage_date::text,
                   'policy', jsonb_build_object(
                       'source', q.policy_source, 'path', q.policy_path, 'ref', q.policy_ref,
                       'version', q.policy_version),
                   'assignment', q.assignment,
                   'waiver', case when q.waiver_expires is null then null else jsonb_build_object(
                       'reason', q.waiver_reason, 'expires', q.waiver_expires::text) end,
                   'outcome', r.outcome)
               order by q.rule_set_source, q.rule_set_path, q.rule_set_id)
        from requirements as q
        left join recorded as r
          on r.dimension = 'rule_set'
         and (r.rule_set_source, r.rule_set_path, r.rule_set_id)
             = (q.rule_set_source, q.rule_set_path, q.rule_set_id)), '[]'::jsonb)
)
from repositories
