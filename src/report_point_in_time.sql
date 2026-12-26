-- Requires the CTEs `repositories` (the one repository: platform, host, owner, repository_id,
-- archived, fork) and `evaluation_date` (one row, column `day`). It defines the scope of
-- `policy_scope.sql` as it stood at the end of that day: the bindings in force then, each policy
-- at the state current then, and the repository properties last observed by then.
-- Whether the repository is archived or a fork has no history and is taken as it is now.
-- `policy_evaluation.sql` follows.
day_end as (
    select ((select day from evaluation_date) + 1 - interval '1 microsecond')::timestamptz
           + interval '1 microsecond' as at
), active as materialized (
    select e.platform, e.host, e.owner, e.source, e.path, e.ref, p.state_id
    from (
        select distinct on (platform, host, owner, repository_id, path, ref)
               platform, host, owner, repository_id, source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) in (select platform, host, owner from repositories)
          and occurred_at < (select at from day_end)
        order by platform, host, owner, repository_id, path, ref, id desc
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
    select r.platform, r.host, r.owner, r.repository_id, h.properties
    from repositories as r
    cross join lateral (
        select properties, coverage
        from repository_property_history
        where repository_id = r.repository_id
          and observed_at < (select at from day_end)
        order by observed_at desc, id desc
        limit 1
    ) as h
    where not r.archived and not r.fork and h.coverage = 'known'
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
