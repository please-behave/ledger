-- Requires the CTEs of the scope and `evaluation_date` (one row, column `day`). A stage is in
-- force from its date, and a waiver until its expiry date. Of the waivers of one repository and
-- Rule Set in the bound policies of its owner, the one that expires last applies.
in_force as materialized (
    select distinct on (k.source, k.path, k.ref, k.version_key, s.position)
           k.source, k.path, k.ref, k.version_key, k.version, s.position,
           s.stage_date, s.minimum_version, s.minimum_version_key
    from (select distinct source, path, ref, version, version_key from active) as k
    join policy_assignment_stages as s
      on (s.source, s.path, s.ref, s.version_key) = (k.source, k.path, k.ref, k.version_key)
    where s.stage_date <= (select day from evaluation_date)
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
), strictest as materialized (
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
), waivers as materialized (
    select distinct on (w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
           w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.reason, w.expires,
           a.source as policy_source, a.path as policy_path, a.ref as policy_ref,
           a.version as policy_version
    from repositories as r
    join active as a on (a.platform, a.host, a.owner) = (r.platform, r.host, r.owner)
    join policy_waivers as w
      on (w.source, w.path, w.ref, w.version_key) = (a.source, a.path, a.ref, a.version_key)
     and w.repository = r.repository
    where w.expires > (select day from evaluation_date)
    order by w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.expires desc,
             a.source, a.path, a.ref
), requirements as materialized (
    select q.*,
           exists (
               select 1 from repository_current_attestations as a
               where a.repository = q.repository and a.execution_points @> array['check']
           ) as evidenced,
           w.reason as waiver_reason, w.expires as waiver_expires
    from strictest as q
    left join waivers as w using (repository, rule_set_source, rule_set_path, rule_set_id)
)
