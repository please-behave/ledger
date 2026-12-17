-- Requires the CTEs `repositories` (the one repository: platform, host, owner, name, repository,
-- archived, fork) and `evaluation_date` (one row, column `day`). It defines the scope of
-- `policy_scope.sql` as it stood at the end of that day: the bindings in force then, each policy
-- at the highest version registered by then, and the repository properties last observed by then.
-- Whether the repository is archived or a fork has no history and is taken as it is now.
-- `policy_evaluation.sql` follows.
day_end as (
    select ((select day from evaluation_date) + 1)::timestamp at time zone 'utc' as at
), active as materialized (
    select e.platform, e.host, e.owner, e.source, e.path, e.ref, p.version, p.version_key
    from (
        select distinct on (platform, host, owner, source, path, ref)
               platform, host, owner, source, path, ref, event
        from policy_binding_events
        where (platform, host, owner) in (select platform, host, owner from repositories)
          and occurred_at < (select at from day_end)
        order by platform, host, owner, source, path, ref, id desc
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
), bound_classes as materialized (
    select a.platform, a.host, a.owner, c.source, c.path, c.ref, c.version_key, c.class_id,
           c.type, c.attribute_name
    from active as a
    join policy_classes as c
      on (c.source, c.path, c.ref, c.version_key) = (a.source, a.path, a.ref, a.version_key)
), class_values as materialized (
    select c.platform, c.host, c.owner, c.source, c.path, c.ref, c.version_key, c.class_id, c.type,
           c.attribute_name, v.value
    from bound_classes as c
    join policy_class_values as v
      on (v.source, v.path, v.ref, v.version_key, v.class_id)
         = (c.source, c.path, c.ref, c.version_key, c.class_id)
), known_properties as materialized (
    select r.platform, r.host, r.owner, r.repository, h.properties
    from repositories as r
    cross join lateral (
        select properties, coverage
        from repository_property_history
        where (platform, host, owner, name) = (r.platform, r.host, r.owner, r.name)
          and observed_at < (select at from day_end)
        order by observed_at desc, id desc
        limit 1
    ) as h
    where not r.archived and not r.fork and h.coverage = 'known'
), members as materialized (
    select r.repository, c.source, c.path, c.ref, c.version_key, c.class_id
    from bound_classes as c
    join repositories as r on (r.platform, r.host, r.owner) = (c.platform, c.host, c.owner)
    where c.type = 'all' and not r.archived and not r.fork
    union all
    select r.repository, v.source, v.path, v.ref, v.version_key, v.class_id
    from class_values as v
    join repositories as r
      on (r.platform, r.host, r.owner, r.repository) = (v.platform, v.host, v.owner, v.value)
    where v.type = 'repositories' and not r.archived
    union all
    select distinct p.repository, v.source, v.path, v.ref, v.version_key, v.class_id
    from class_values as v
    join known_properties as p on (p.platform, p.host, p.owner) = (v.platform, v.host, v.owner)
    where v.type = 'attribute' and (p.properties -> v.attribute_name) ? v.value
)
