-- The classes of the repositories in the CTE `repositories` (platform, host, owner,
-- repository_id, fork, archived): the active policy bindings at the current states of their policies and the classes
-- each repository belongs to. A binding and a policy belong to the repository that the policy comes
-- from, and `source` is the name that the owner bound it under. That name does not change, so that
-- it can decide between equal policies; a read shows `policy_source_shown` of it. It does not depend
-- on the date. The class values and the known properties are read once before the members are
-- matched in memory: the planner underestimates the rows of these CTEs and would otherwise look the
-- values and properties up once per class and repository. A class names a repository by any name that leads to it.
active as materialized (
    select e.platform, e.host, e.owner, e.source, e.path, e.ref, p.state_id
    from (
        select distinct on (platform, host, owner, repository_id, path, ref)
               platform, host, owner, repository_id, source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) in (select platform, host, owner from repositories)
        order by platform, host, owner, repository_id, path, ref, id desc
    ) as e
    cross join lateral (
        select id as state_id
        from policy_states
        where (repository_id, path, ref) = (e.repository_id, e.path, e.ref)
          and became_current
        order by registered_at desc, id desc
        limit 1
    ) as p
    where e.event = 'bound'
), bound_classes as materialized (
    select a.platform, a.host, a.owner, a.source, a.path, a.ref, a.state_id, c.class_id,
           c.type, c.attribute_name
    from active as a
    join policy_state_classes as c on c.state_id = a.state_id
), class_values as materialized (
    select c.platform, c.host, c.owner, c.source, c.path, c.ref, c.state_id, c.class_id, c.type,
           c.attribute_name, v.value
    from bound_classes as c
    join policy_state_class_values as v
      on (v.state_id, v.class_id) = (c.state_id, c.class_id)
), known_properties as materialized (
    select r.platform, r.host, r.owner, r.repository_id, p.properties
    from repositories as r
    join repository_properties as p
      on p.repository_id = r.repository_id
    where not r.archived and not r.fork and p.coverage = 'known'
), members as materialized (
    select r.repository_id, c.source, c.path, c.ref, c.state_id, c.class_id
    from bound_classes as c
    join repositories as r on (r.platform, r.host, r.owner) = (c.platform, c.host, c.owner)
    where c.type = 'all' and not r.archived and not r.fork
    union all
    select distinct r.repository_id, v.source, v.path, v.ref, v.state_id, v.class_id
    from class_values as v
    join repository_names as named on named.name = v.value
    join repositories as r
      on (r.platform, r.host, r.owner, r.repository_id)
         = (v.platform, v.host, v.owner, named.repository_id)
    where v.type = 'repositories' and not r.archived
    union all
    select distinct p.repository_id, v.source, v.path, v.ref, v.state_id, v.class_id
    from class_values as v
    join known_properties as p on (p.platform, p.host, p.owner) = (v.platform, v.host, v.owner)
    where v.type = 'attribute' and (p.properties -> v.attribute_name) ? v.value
)
