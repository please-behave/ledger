-- The policies bound to one owner ($1 to $3) at the end of the day $6, each at the state
-- current then, as `report_point_in_time.sql` decides them, with the class
-- definitions, the assignments with their stages, started or ahead on that day, and the waivers of
-- that state. Requires the CTE `visible` of the viewer; an owner of whom the viewer sees no
-- repository has no policies and no recorded bindings. Classes and waivers list only the
-- names that lead to repositories the viewer can see.
visible_names as (
    select name from repository_names where repository_id in (select repository_id from visible)
), seen as (
    select exists (
        select 1 from repository_inventory
        where (platform, host, owner) = ($1, $2, $3)
          and repository_id in (select repository_id from visible)
    ) as owner_seen
), day_end as (
    select ($6::date + 1 - interval '1 microsecond')::timestamptz + interval '1 microsecond' as at
), active as materialized (
    select policy_source_shown(
               e.repository_id, e.source, e.repository_id in (select repository_id from visible)) as source,
           e.path, e.ref, p.state_id
    from (
        select distinct on (repository_id, path, ref) repository_id, source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) = ($1, $2, $3)
          and occurred_at < (select at from day_end)
          and (select owner_seen from seen)
        order by repository_id, path, ref, id desc
    ) as e
    cross join lateral (
        select id as state_id
        from policy_states
        where (repository_id, path, ref) = (e.repository_id, e.path, e.ref)
          and became_current
          and registered_at < (select at from day_end)
        order by registered_at desc, id desc
        limit 1
    ) as p
    where e.event = 'bound'
)
select jsonb_build_object(
    'bindings_recorded_since', (
        select min(occurred_at)::date::text
        from policy_binding_events
        where (platform, host, owner) = ($1, $2, $3) and (select owner_seen from seen)),
    'policies', coalesce((
        select jsonb_agg(jsonb_build_object(
            'source', a.source, 'path', a.path, 'ref', a.ref, 'version', p.version,
            'registration', p.id::text, 'commit', p.commit_sha,
            'registered_at', to_char(p.registered_at at time zone 'utc',
                                     'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
            'classes', coalesce((
                select jsonb_agg(jsonb_build_object('id', c.class_id, 'type', c.type)
                    || case c.type
                           when 'attribute' then jsonb_build_object(
                               'name', c.attribute_name,
                               'values', coalesce((
                                   select jsonb_agg(v.value order by v.value)
                                   from policy_state_class_values as v
                                   where (v.state_id, v.class_id) = (c.state_id, c.class_id)
                               ), '[]'::jsonb))
                           when 'repositories' then jsonb_build_object(
                               'repositories', coalesce((
                                   select jsonb_agg(v.value order by v.value)
                                   from policy_state_class_values as v
                                   where (v.state_id, v.class_id) = (c.state_id, c.class_id)
                                     and v.value in (select name from visible_names)
                               ), '[]'::jsonb))
                           else '{}'::jsonb
                       end
                    order by c.class_id)
                from policy_state_classes as c
                where c.state_id = a.state_id
            ), '[]'::jsonb),
            'assignments', coalesce((
                select jsonb_agg(jsonb_build_object(
                    'position', g.position,
                    'set', jsonb_build_object(
                        'source', g.rule_set_source, 'path', g.rule_set_path, 'id', g.rule_set_id),
                    'classes', coalesce((
                        select jsonb_agg(ac.class_id order by ac.class_id)
                        from policy_state_assignment_classes as ac
                        where (ac.state_id, ac.position) = (g.state_id, g.position)
                    ), '[]'::jsonb),
                    'required_since', (
                        select min(s.stage_date)::text
                        from policy_state_assignment_stages as s
                        where (s.state_id, s.position) = (g.state_id, g.position)),
                    'stage', (
                        select jsonb_build_object(
                            'date', s.stage_date::text, 'minimum_version', s.minimum_version)
                        from policy_state_assignment_stages as s
                        where (s.state_id, s.position) = (g.state_id, g.position)
                          and s.stage_date <= $6::date
                        order by s.stage_date desc
                        limit 1),
                    'stages', coalesce((
                        select jsonb_agg(jsonb_build_object(
                            'date', s.stage_date::text, 'minimum_version', s.minimum_version,
                            'started', s.stage_date <= $6::date)
                            order by s.stage_date)
                        from policy_state_assignment_stages as s
                        where (s.state_id, s.position) = (g.state_id, g.position)
                    ), '[]'::jsonb))
                    order by g.position)
                from policy_state_assignments as g
                where g.state_id = a.state_id
            ), '[]'::jsonb),
            'waivers', coalesce((
                select jsonb_agg(jsonb_build_object(
                    'repository', w.repository,
                    'set', jsonb_build_object(
                        'source', w.rule_set_source, 'path', w.rule_set_path, 'id', w.rule_set_id),
                    'reason', w.reason, 'expires', w.expires::text,
                    'in_force', w.expires > $6::date)
                    order by w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
                from policy_state_waivers as w
                where w.state_id = a.state_id
                  and w.repository in (select name from visible_names)
            ), '[]'::jsonb))
            order by a.source, a.path, a.ref, a.state_id)
        from active as a
        join policy_states as p on p.id = a.state_id
    ), '[]'::jsonb)
)
