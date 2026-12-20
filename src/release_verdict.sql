-- Requires the CTEs `verdict_releases` (repository, commit_sha, day: the UTC day of a release),
-- `latest_check` and `compliance` of `rule_set_compliance_query!` for the newest check attestation
-- of each release commit. It evaluates the policies of `report_point_in_time.sql` and
-- `policy_evaluation.sql` as they stood at the end of each day, once per repository and day for all
-- releases together, and states per release the Rule Sets required then, those of them waived
-- and those met by the compliance of exactly the release commit, the minimum version included.
day_repositories as (
    select distinct v.repository, v.day, (v.day + 1)::timestamp at time zone 'utc' as day_end,
           i.platform, i.host, i.owner, i.name, i.archived, i.fork
    from verdict_releases as v
    join repository_inventory as i on i.repository = v.repository
), owner_days as (
    select distinct platform, host, owner, day, day_end from day_repositories
), active as materialized (
    select o.day, o.platform, o.host, o.owner, e.source, e.path, e.ref, p.version_key
    from owner_days as o
    cross join lateral (
        select distinct on (b.source, b.path, b.ref) b.source, b.path, b.ref, b.event
        from policy_binding_events as b
        where (b.platform, b.host, b.owner) = (o.platform, o.host, o.owner)
          and b.occurred_at < o.day_end
        order by b.source, b.path, b.ref, b.id desc
    ) as e
    cross join lateral (
        select r.version_key
        from policy_registrations as r
        where (r.source, r.path, r.ref) = (e.source, e.path, e.ref)
          and r.registered_at < o.day_end
        order by r.version_key desc
        limit 1
    ) as p
    where e.event = 'bound'
), bound_classes as materialized (
    select a.day, a.platform, a.host, a.owner, c.source, c.path, c.ref, c.version_key, c.class_id,
           c.type, c.attribute_name
    from active as a
    join policy_classes as c
      on (c.source, c.path, c.ref, c.version_key) = (a.source, a.path, a.ref, a.version_key)
), class_values as materialized (
    select c.day, c.platform, c.host, c.owner, c.source, c.path, c.ref, c.version_key, c.class_id,
           c.type, c.attribute_name, v.value
    from bound_classes as c
    join policy_class_values as v
      on (v.source, v.path, v.ref, v.version_key, v.class_id)
         = (c.source, c.path, c.ref, c.version_key, c.class_id)
), known_properties as materialized (
    select r.day, r.platform, r.host, r.owner, r.repository, h.properties
    from day_repositories as r
    cross join lateral (
        select properties, coverage
        from repository_property_history
        where (platform, host, owner, name) = (r.platform, r.host, r.owner, r.name)
          and observed_at < r.day_end
        order by observed_at desc, id desc
        limit 1
    ) as h
    where not r.archived and not r.fork and h.coverage = 'known'
), members as materialized (
    select r.day, r.repository, c.source, c.path, c.ref, c.version_key, c.class_id
    from bound_classes as c
    join day_repositories as r
      on (r.platform, r.host, r.owner, r.day) = (c.platform, c.host, c.owner, c.day)
    where c.type = 'all' and not r.archived and not r.fork
    union all
    select r.day, r.repository, v.source, v.path, v.ref, v.version_key, v.class_id
    from class_values as v
    join day_repositories as r
      on (r.platform, r.host, r.owner, r.repository, r.day)
         = (v.platform, v.host, v.owner, v.value, v.day)
    where v.type = 'repositories' and not r.archived
    union all
    select distinct p.day, p.repository, v.source, v.path, v.ref, v.version_key, v.class_id
    from class_values as v
    join known_properties as p on (p.platform, p.host, p.owner, p.day) = (v.platform, v.host, v.owner, v.day)
    where v.type = 'attribute' and (p.properties -> v.attribute_name) ? v.value
), member_classes as materialized (
    select distinct day, source, path, ref, version_key, class_id from members
), in_force as materialized (
    select distinct on (k.day, k.source, k.path, k.ref, k.version_key, s.position)
           k.day, k.source, k.path, k.ref, k.version_key, s.position, s.stage_date,
           s.minimum_version_key
    from (select distinct day, source, path, ref, version_key from active) as k
    join policy_assignment_stages as s
      on (s.source, s.path, s.ref, s.version_key) = (k.source, k.path, k.ref, k.version_key)
    where s.stage_date <= k.day
    order by k.day, k.source, k.path, k.ref, k.version_key, s.position, s.stage_date desc
), class_requirements as materialized (
    -- Only the classes that a repository of a release belonged to on its day: the choice per class
    -- is the one of `policy_evaluation.sql`, which other classes cannot change.
    select distinct on (f.day, ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
                        g.rule_set_source, g.rule_set_path, g.rule_set_id)
           f.day, ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
           g.rule_set_source, g.rule_set_path, g.rule_set_id,
           f.minimum_version_key, f.stage_date, f.position as assignment
    from in_force as f
    join policy_assignment_classes as ac
      on (ac.source, ac.path, ac.ref, ac.version_key, ac.position)
         = (f.source, f.path, f.ref, f.version_key, f.position)
    join policy_assignments as g
      on (g.source, g.path, g.ref, g.version_key, g.position)
         = (f.source, f.path, f.ref, f.version_key, f.position)
    where (f.day, ac.source, ac.path, ac.ref, ac.version_key, ac.class_id)
          in (select day, source, path, ref, version_key, class_id from member_classes)
    order by f.day, ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
             g.rule_set_source, g.rule_set_path, g.rule_set_id,
             f.minimum_version_key desc, f.stage_date, f.position
), strictest as materialized (
    select distinct on (m.day, m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id)
           m.day, m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id,
           q.minimum_version_key
    from members as m
    join class_requirements as q
      on (q.day, q.source, q.path, q.ref, q.version_key, q.class_id)
         = (m.day, m.source, m.path, m.ref, m.version_key, m.class_id)
    order by m.day, m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id,
             q.minimum_version_key desc, q.stage_date, q.source, q.path, q.ref, q.assignment
), waived as materialized (
    select distinct r.day, w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id
    from day_repositories as r
    join active as a on (a.platform, a.host, a.owner, a.day) = (r.platform, r.host, r.owner, r.day)
    join policy_waivers as w
      on (w.source, w.path, w.ref, w.version_key) = (a.source, a.path, a.ref, a.version_key)
     and w.repository = r.repository
    where w.expires > r.day
), judged as (
    select s.*, w.repository is not null as waived
    from strictest as s
    left join waived as w using (day, repository, rule_set_source, rule_set_path, rule_set_id)
)
select v.repository, v.commit_sha, v.day,
       c.id is null or not exists (
           select 1 from repository_state_intervals as i
           where i.repository = v.repository
             and i.valid_from < (v.day + 1)::timestamp at time zone 'utc'
             and i.valid_from <= now()
       ) as not_knowable,
       count(j.repository) as required,
       count(*) filter (where j.waived) as waived,
       count(*) filter (where not j.waived and exists (
           select 1 from compliance as m
           where m.attestation_id = c.id
             and (m.source, m.path, m.id) = (j.rule_set_source, j.rule_set_path, j.rule_set_id)
             and m.complete
             and array[split_part(m.version, '.', 1)::numeric, split_part(m.version, '.', 2)::numeric,
                       coalesce(nullif(split_part(m.version, '.', 3), '')::numeric, 0)]
                 >= j.minimum_version_key
       )) as met
from verdict_releases as v
left join latest_check as c using (repository, commit_sha)
left join judged as j on (j.repository, j.day) = (v.repository, v.day)
group by v.repository, v.commit_sha, v.day, c.id
