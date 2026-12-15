-- The scope of the repositories in the CTE `repositories` (platform, host, owner, name, repository,
-- fork, archived): the active policy bindings at their highest versions, the classes each
-- repository belongs to and the assignments that apply to it. It does not depend on the date.
active as materialized (
    select e.platform, e.host, e.owner, e.source, e.path, e.ref, p.version, p.version_key
    from (
        select distinct on (platform, host, owner, source, path, ref)
               platform, host, owner, source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) in (select platform, host, owner from repositories)
        order by platform, host, owner, source, path, ref, id desc
    ) as e
    cross join lateral (
        select version, version_key
        from policy_registrations
        where (source, path, ref) = (e.source, e.path, e.ref)
        order by version_key desc
        limit 1
    ) as p
    where e.event = 'bound'
), bound_classes as materialized (
    select a.platform, a.host, a.owner, c.source, c.path, c.ref, c.version_key, c.class_id,
           c.type, c.attribute_name
    from active as a
    join policy_classes as c
      on (c.source, c.path, c.ref, c.version_key) = (a.source, a.path, a.ref, a.version_key)
), members as materialized (
    select r.repository, c.source, c.path, c.ref, c.version_key, c.class_id
    from bound_classes as c
    join repositories as r on (r.platform, r.host, r.owner) = (c.platform, c.host, c.owner)
    where not r.archived
      and case c.type
          when 'repositories' then exists (
              select 1 from policy_class_values as v
              where (v.source, v.path, v.ref, v.version_key, v.class_id)
                    = (c.source, c.path, c.ref, c.version_key, c.class_id)
                and v.value = r.repository
          )
          when 'all' then not r.fork
          else not r.fork and exists (
              select 1
              from repository_properties as p
              join policy_class_values as v
                on (v.source, v.path, v.ref, v.version_key, v.class_id)
                   = (c.source, c.path, c.ref, c.version_key, c.class_id)
              where (p.platform, p.host, p.owner, p.name) = (r.platform, r.host, r.owner, r.name)
                and p.coverage = 'known'
                and (p.properties -> c.attribute_name) ? v.value
          )
      end
), scoped as (
    select m.repository, g.rule_set_source, g.rule_set_path, g.rule_set_id,
           g.source, g.path, g.ref, g.version_key, g.position
    from members as m
    join policy_assignment_classes as ac
      on (ac.source, ac.path, ac.ref, ac.version_key, ac.class_id)
         = (m.source, m.path, m.ref, m.version_key, m.class_id)
    join policy_assignments as g
      on (g.source, g.path, g.ref, g.version_key, g.position)
         = (ac.source, ac.path, ac.ref, ac.version_key, ac.position)
)
