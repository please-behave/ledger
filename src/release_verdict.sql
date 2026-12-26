-- Requires the CTEs `verdict_releases` (repository_id, commit_sha, day: the day of a release),
-- `latest_check` and `compliance` of `rule_set_compliance_query!` for the newest check attestation
-- of each release commit, and `visible` of the viewer. It evaluates the policies of
-- `report_point_in_time.sql` and `policy_evaluation.sql` as they stood at the end of each day, once per repository and day for all
-- releases together, and states per release the Rule Sets required then, those of them waived
-- and those met by the compliance of exactly the release commit, the minimum version included,
-- with the list of the required Rule Sets behind the counts, a failing one with its members that
-- do not pass.
day_repositories as (
    select distinct v.repository_id, v.day,
           (v.day + 1 - interval '1 microsecond')::timestamptz + interval '1 microsecond' as day_end,
           i.platform, i.host, i.owner, i.archived, i.fork
    from verdict_releases as v
    join repository_inventory as i on i.repository_id = v.repository_id
), owner_days as (
    select distinct platform, host, owner, day, day_end from day_repositories
), active as materialized (
    select o.day, o.platform, o.host, o.owner, e.source, e.path, e.ref, p.state_id
    from owner_days as o
    cross join lateral (
        select distinct on (b.repository_id, b.path, b.ref)
               b.repository_id, b.source, b.path, b.ref, b.event
        from policy_binding_events as b
        where (b.platform, b.host, b.owner) = (o.platform, o.host, o.owner)
          and b.occurred_at < o.day_end
        order by b.repository_id, b.path, b.ref, b.id desc
    ) as e
    cross join lateral (
        select r.id as state_id
        from policy_states as r
        where (r.repository_id, r.path, r.ref) = (e.repository_id, e.path, e.ref)
          and r.became_current
          and r.registered_at < o.day_end
        order by r.registered_at desc, r.id desc
        limit 1
    ) as p
    where e.event = 'bound'
), bound_classes as materialized (
    select a.day, a.platform, a.host, a.owner, a.source, a.path, a.ref, a.state_id, c.class_id,
           c.type, c.attribute_name
    from active as a
    join policy_state_classes as c on c.state_id = a.state_id
), class_values as materialized (
    select c.day, c.platform, c.host, c.owner, c.source, c.path, c.ref, c.state_id, c.class_id,
           c.type, c.attribute_name, v.value
    from bound_classes as c
    join policy_state_class_values as v
      on (v.state_id, v.class_id) = (c.state_id, c.class_id)
), known_properties as materialized (
    select r.day, r.platform, r.host, r.owner, r.repository_id, h.properties
    from day_repositories as r
    cross join lateral (
        select properties, coverage
        from repository_property_history
        where repository_id = r.repository_id
          and observed_at < r.day_end
        order by observed_at desc, id desc
        limit 1
    ) as h
    where not r.archived and not r.fork and h.coverage = 'known'
), members as materialized (
    select r.day, r.repository_id, c.source, c.path, c.ref, c.state_id, c.class_id
    from bound_classes as c
    join day_repositories as r
      on (r.platform, r.host, r.owner, r.day) = (c.platform, c.host, c.owner, c.day)
    where c.type = 'all' and not r.archived and not r.fork
    union all
    select distinct r.day, r.repository_id, v.source, v.path, v.ref, v.state_id, v.class_id
    from class_values as v
    join repository_names as named on named.name = v.value
    join day_repositories as r
      on (r.platform, r.host, r.owner, r.repository_id, r.day)
         = (v.platform, v.host, v.owner, named.repository_id, v.day)
    where v.type = 'repositories' and not r.archived
    union all
    select distinct p.day, p.repository_id, v.source, v.path, v.ref, v.state_id, v.class_id
    from class_values as v
    join known_properties as p on (p.platform, p.host, p.owner, p.day) = (v.platform, v.host, v.owner, v.day)
    where v.type = 'attribute' and (p.properties -> v.attribute_name) ? v.value
), member_classes as materialized (
    select distinct day, state_id, class_id from members
), in_force as materialized (
    select distinct on (k.day, k.state_id, s.position)
           k.day, k.state_id, s.position, s.stage_date,
           s.minimum_version, s.minimum_version_key
    from (select distinct day, state_id from active) as k
    join policy_state_assignment_stages as s on s.state_id = k.state_id
    where s.stage_date <= k.day
    order by k.day, k.state_id, s.position, s.stage_date desc
), class_requirements as materialized (
    -- Only the classes that a repository of a release belonged to on its day: the choice per class
    -- is the one of `policy_evaluation.sql`, which other classes cannot change.
    select distinct on (f.day, ac.state_id, ac.class_id,
                        g.rule_set_source, g.rule_set_path, g.rule_set_id)
           f.day, ac.state_id, ac.class_id,
           g.rule_set_source, g.rule_set_path, g.rule_set_id,
           f.minimum_version, f.minimum_version_key, f.stage_date,
           f.position as assignment
    from in_force as f
    join policy_state_assignment_classes as ac
      on (ac.state_id, ac.position) = (f.state_id, f.position)
    join policy_state_assignments as g
      on (g.state_id, g.position) = (f.state_id, f.position)
    where (f.day, ac.state_id, ac.class_id) in (select day, state_id, class_id from member_classes)
    order by f.day, ac.state_id, ac.class_id,
             g.rule_set_source, g.rule_set_path, g.rule_set_id,
             f.minimum_version_key desc, f.stage_date, f.position
), strictest as materialized (
    select distinct on (m.day, m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id)
           m.day, m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id,
           q.minimum_version, q.minimum_version_key, m.source as policy_source,
           m.path as policy_path, m.ref as policy_ref, q.state_id as policy_state
    from members as m
    join class_requirements as q
      on (q.day, q.state_id, q.class_id) = (m.day, m.state_id, m.class_id)
    order by m.day, m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id,
             q.minimum_version_key desc, q.stage_date, m.source, m.path, m.ref,
             q.state_id, q.assignment
), waivers as materialized (
    select distinct on (r.day, r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
           r.day, r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.reason,
           w.expires
    from day_repositories as r
    join active as a on (a.platform, a.host, a.owner, a.day) = (r.platform, r.host, r.owner, r.day)
    join repository_names as named on named.repository_id = r.repository_id
    join policy_state_waivers as w on w.state_id = a.state_id and w.repository = named.name
    where w.expires > r.day
    order by r.day, r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id,
             w.expires desc, a.source, a.path, a.ref, a.state_id
), judged as (
    -- Per release and required Rule Set the version of it that the check attestation of the
    -- commit binds, chosen as `policy_outcome.sql` chooses it, and whether it is met.
    select v.repository_id, v.commit_sha, v.day, s.rule_set_source, s.rule_set_path,
           s.rule_set_id, s.minimum_version, s.policy_source, s.policy_path, s.policy_ref,
           s.policy_state, w.reason as waiver_reason, w.expires as waiver_expires,
           bound.version as bound_version, bound.complete as bound_complete,
           case when w.repository_id is null and not bound.complete
                     and bound.version_key >= s.minimum_version_key
                then bound.non_passing_members::jsonb end as failing_members,
           coalesce(w.repository_id is null and bound.complete
                    and bound.version_key >= s.minimum_version_key, false) as met
    from verdict_releases as v
    join latest_check as c using (repository_id, commit_sha)
    join strictest as s on (s.repository_id, s.day) = (v.repository_id, v.day)
    left join waivers as w
      on (w.day, w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (s.day, s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
    left join lateral (
        select m.version, m.complete, m.non_passing_members, k.version_key
        from compliance as m
        cross join lateral (
            select array[split_part(m.version, '.', 1)::numeric,
                         split_part(m.version, '.', 2)::numeric,
                         coalesce(nullif(split_part(m.version, '.', 3), '')::numeric, 0)]
                       as version_key
        ) as k
        where m.attestation_id = c.id
          and (m.source, m.path, m.id) = (s.rule_set_source, s.rule_set_path, s.rule_set_id)
        order by k.version_key >= s.minimum_version_key desc, m.complete desc, k.version_key desc
        limit 1
    ) as bound on true
)
select v.repository_id, v.commit_sha, v.day,
       c.id is null or not exists (
           select 1 from repository_state_intervals as i
           where i.repository_id = v.repository_id
             and i.valid_from < (v.day + 1 - interval '1 microsecond')::timestamptz
                                + interval '1 microsecond'
             and i.valid_from <= now()
       ) as not_knowable,
       count(j.repository_id) as required,
       count(*) filter (where j.waiver_expires is not null) as waived,
       count(*) filter (where j.met) as met,
       coalesce(jsonb_agg(jsonb_build_object(
           'set', jsonb_build_object(
               'source', j.rule_set_source, 'path', j.rule_set_path, 'id', j.rule_set_id),
           'minimum_version', j.minimum_version,
           'policy', jsonb_build_object(
               'source', policy_source_shown(
                   p.repository_id, j.policy_source,
                   p.repository_id in (select repository_id from visible)),
               'path', j.policy_path, 'ref', j.policy_ref,
               'version', p.version, 'registration', p.id::text, 'commit', p.commit_sha,
               'registered_at', to_char(p.registered_at at time zone 'utc',
                                        'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')),
           'waiver', case when j.waiver_expires is null then null else jsonb_build_object(
               'reason', j.waiver_reason, 'expires', j.waiver_expires::text) end,
           'met', j.met,
           'bound', case when j.bound_version is null then null else jsonb_build_object(
               'version', j.bound_version, 'complete', j.bound_complete) end)
           || case when j.failing_members is null then '{}'::jsonb
                   else jsonb_build_object('non_passing_members', j.failing_members) end
           order by j.rule_set_source, j.rule_set_path, j.rule_set_id)
           filter (where j.repository_id is not null), '[]'::jsonb) as sets
from verdict_releases as v
left join latest_check as c using (repository_id, commit_sha)
left join judged as j using (repository_id, commit_sha, day)
left join policy_states as p on p.id = j.policy_state
group by v.repository_id, v.commit_sha, v.day, c.id
