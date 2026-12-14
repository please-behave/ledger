-- Requires the CTEs of the scope. A stage is in force from its date, counted in UTC.
in_force as materialized (
    select distinct on (k.source, k.path, k.ref, k.version_key, s.position)
           k.source, k.path, k.ref, k.version_key, k.version, s.position,
           s.stage_date, s.minimum_version, s.minimum_version_key
    from (select distinct source, path, ref, version, version_key from active) as k
    join policy_assignment_stages as s
      on (s.source, s.path, s.ref, s.version_key) = (k.source, k.path, k.ref, k.version_key)
    where s.stage_date <= (statement_timestamp() at time zone 'utc')::date
    order by k.source, k.path, k.ref, k.version_key, s.position, s.stage_date desc
), class_requirements as materialized (
    select distinct on (ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
                        g.rule_set_source, g.rule_set_path, g.rule_set_id)
           ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
           g.rule_set_source, g.rule_set_path, g.rule_set_id,
           f.minimum_version, f.minimum_version_key, f.stage_date,
           f.version as policy_version, f.position as assignment
    from in_force as f
    join policy_assignment_classes as ac
      on (ac.source, ac.path, ac.ref, ac.version_key, ac.position)
         = (f.source, f.path, f.ref, f.version_key, f.position)
    join policy_assignments as g
      on (g.source, g.path, g.ref, g.version_key, g.position)
         = (f.source, f.path, f.ref, f.version_key, f.position)
    order by ac.source, ac.path, ac.ref, ac.version_key, ac.class_id,
             g.rule_set_source, g.rule_set_path, g.rule_set_id,
             f.minimum_version_key desc, f.stage_date, f.position
), requirements as materialized (
    select distinct on (m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id)
           m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id,
           q.minimum_version, q.minimum_version_key, q.stage_date,
           q.source as policy_source, q.path as policy_path, q.ref as policy_ref,
           q.policy_version, q.assignment
    from members as m
    join class_requirements as q
      on (q.source, q.path, q.ref, q.version_key, q.class_id)
         = (m.source, m.path, m.ref, m.version_key, m.class_id)
    order by m.repository, q.rule_set_source, q.rule_set_path, q.rule_set_id,
             q.minimum_version_key desc, q.stage_date, q.source, q.path, q.ref, q.assignment
), evaluated as materialized (
    select q.*, bound.version as bound_version, coalesce(bound.non_passing_members, '[]'::jsonb) as non_passing_members,
           case
               when not evidence.present then 'no_evidence'
               when bound.version is null then 'missing'
               when bound.version_key < q.minimum_version_key then 'outdated'
               when bound.registered and bound.complete then 'met'
               else 'failing'
           end as outcome
    from requirements as q
    cross join lateral (
        select exists (
            select 1 from repository_current_attestations as a
            where a.repository = q.repository and a.execution_points @> array['check']
        ) as present
    ) as evidence
    left join lateral (
        select c.version, c.registered, c.complete, c.non_passing_members, k.version_key
        from repository_current_rule_set_completeness as c
        cross join lateral (
            select array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                         coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)] as version_key
        ) as k
        where c.repository = q.repository
          and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
              = (q.rule_set_source, q.rule_set_path, q.rule_set_id)
        order by k.version_key >= q.minimum_version_key desc, c.complete desc, k.version_key desc
        limit 1
    ) as bound on true
)
