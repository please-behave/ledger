-- The policies bound to one owner ($1 to $3) at the end of the day $6 in UTC, each at the highest
-- version registered by then, as `report_point_in_time.sql` decides them, with the class
-- definitions, the assignments with their stages, started or ahead on that day, and the waivers of
-- that version. Requires the CTE `visible` of the viewer; an owner of whom the viewer sees no
-- repository has no policies and no recorded bindings. Repository identities in classes and
-- waivers are listed only for repositories the viewer can see.
seen as (
    select exists (
        select 1 from repository_inventory
        where (platform, host, owner) = ($1, $2, $3)
          and repository in (select repository from visible)
    ) as owner_seen
), day_end as (
    select ($6::date + 1)::timestamp at time zone 'utc' as at
), active as materialized (
    select e.source, e.path, e.ref, p.version, p.version_key
    from (
        select distinct on (source, path, ref) source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) = ($1, $2, $3)
          and occurred_at < (select at from day_end)
          and (select owner_seen from seen)
        order by source, path, ref, id desc
    ) as e
    cross join lateral (
        select version, version_key
        from policy_registrations
        where (source, path, ref) = (e.source, e.path, e.ref)
          and registered_at < (select at from day_end)
        order by version_key desc
        limit 1
    ) as p
    where e.event = 'bound'
)
select jsonb_build_object(
    'bindings_recorded_since', (
        select ((min(occurred_at) at time zone 'utc')::date)::text
        from policy_binding_events
        where (platform, host, owner) = ($1, $2, $3) and (select owner_seen from seen)),
    'policies', coalesce((
        select jsonb_agg(jsonb_build_object(
            'source', a.source, 'path', a.path, 'ref', a.ref, 'version', a.version,
            'classes', coalesce((
                select jsonb_agg(jsonb_build_object('id', c.class_id, 'type', c.type)
                    || case c.type
                           when 'attribute' then jsonb_build_object(
                               'name', c.attribute_name,
                               'values', coalesce((
                                   select jsonb_agg(v.value order by v.value)
                                   from policy_class_values as v
                                   where (v.source, v.path, v.ref, v.version_key, v.class_id)
                                         = (c.source, c.path, c.ref, c.version_key, c.class_id)
                               ), '[]'::jsonb))
                           when 'repositories' then jsonb_build_object(
                               'repositories', coalesce((
                                   select jsonb_agg(v.value order by v.value)
                                   from policy_class_values as v
                                   where (v.source, v.path, v.ref, v.version_key, v.class_id)
                                         = (c.source, c.path, c.ref, c.version_key, c.class_id)
                                     and v.value in (select repository from visible)
                               ), '[]'::jsonb))
                           else '{}'::jsonb
                       end
                    order by c.class_id)
                from policy_classes as c
                where (c.source, c.path, c.ref, c.version_key)
                      = (a.source, a.path, a.ref, a.version_key)
            ), '[]'::jsonb),
            'assignments', coalesce((
                select jsonb_agg(jsonb_build_object(
                    'position', g.position,
                    'set', jsonb_build_object(
                        'source', g.rule_set_source, 'path', g.rule_set_path, 'id', g.rule_set_id),
                    'classes', coalesce((
                        select jsonb_agg(ac.class_id order by ac.class_id)
                        from policy_assignment_classes as ac
                        where (ac.source, ac.path, ac.ref, ac.version_key, ac.position)
                              = (g.source, g.path, g.ref, g.version_key, g.position)
                    ), '[]'::jsonb),
                    'required_since', (
                        select min(s.stage_date)::text
                        from policy_assignment_stages as s
                        where (s.source, s.path, s.ref, s.version_key, s.position)
                              = (g.source, g.path, g.ref, g.version_key, g.position)),
                    'stage', (
                        select jsonb_build_object(
                            'date', s.stage_date::text, 'minimum_version', s.minimum_version)
                        from policy_assignment_stages as s
                        where (s.source, s.path, s.ref, s.version_key, s.position)
                              = (g.source, g.path, g.ref, g.version_key, g.position)
                          and s.stage_date <= $6::date
                        order by s.stage_date desc
                        limit 1),
                    'stages', coalesce((
                        select jsonb_agg(jsonb_build_object(
                            'date', s.stage_date::text, 'minimum_version', s.minimum_version,
                            'started', s.stage_date <= $6::date)
                            order by s.stage_date)
                        from policy_assignment_stages as s
                        where (s.source, s.path, s.ref, s.version_key, s.position)
                              = (g.source, g.path, g.ref, g.version_key, g.position)
                    ), '[]'::jsonb))
                    order by g.position)
                from policy_assignments as g
                where (g.source, g.path, g.ref, g.version_key)
                      = (a.source, a.path, a.ref, a.version_key)
            ), '[]'::jsonb),
            'waivers', coalesce((
                select jsonb_agg(jsonb_build_object(
                    'repository', w.repository,
                    'set', jsonb_build_object(
                        'source', w.rule_set_source, 'path', w.rule_set_path, 'id', w.rule_set_id),
                    'reason', w.reason, 'expires', w.expires::text,
                    'in_force', w.expires > $6::date)
                    order by w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
                from policy_waivers as w
                where (w.source, w.path, w.ref, w.version_key)
                      = (a.source, a.path, a.ref, a.version_key)
                  and w.repository in (select repository from visible)
            ), '[]'::jsonb))
            order by a.source, a.path, a.ref)
        from active as a
    ), '[]'::jsonb)
)
