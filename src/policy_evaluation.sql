-- Requires the CTEs of the scope and `evaluation_date` (one row, column `day`). A stage is in
-- force from its date, and a waiver until its expiry date. Of the waivers of one repository and
-- Rule Set in the bound policies of its owner, the one that expires last applies.
in_force as materialized (
    select distinct on (k.state_id, s.position)
           k.source, k.path, k.ref, k.state_id, s.position,
           s.stage_date, s.minimum_version, s.minimum_version_key
    from (select distinct source, path, ref, state_id from active) as k
    join policy_state_assignment_stages as s on s.state_id = k.state_id
    where s.stage_date <= (select day from evaluation_date)
    order by k.state_id, s.position, s.stage_date desc
), class_requirements as materialized (
    select distinct on (ac.state_id, ac.class_id,
                        g.rule_set_source, g.rule_set_path, g.rule_set_id)
           f.source, f.path, f.ref, ac.state_id, ac.class_id,
           g.rule_set_source, g.rule_set_path, g.rule_set_id,
           f.minimum_version, f.minimum_version_key, f.stage_date,
           f.position as assignment
    from in_force as f
    join policy_state_assignment_classes as ac
      on (ac.state_id, ac.position) = (f.state_id, f.position)
    join policy_state_assignments as g
      on (g.state_id, g.position) = (f.state_id, f.position)
    order by ac.state_id, ac.class_id,
             g.rule_set_source, g.rule_set_path, g.rule_set_id,
             f.minimum_version_key desc, f.stage_date, f.position
), strictest as materialized (
    select distinct on (m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id)
           m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id,
           q.minimum_version, q.minimum_version_key, q.stage_date,
           q.source as policy_source, q.path as policy_path, q.ref as policy_ref,
           q.state_id as policy_state, q.assignment
    from members as m
    join class_requirements as q
      on (q.state_id, q.class_id) = (m.state_id, m.class_id)
    order by m.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id,
             q.minimum_version_key desc, q.stage_date, q.source, q.path, q.ref, q.assignment
), waivers as materialized (
    select distinct on (r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
           r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.reason, w.expires,
           a.source as policy_source, a.path as policy_path, a.ref as policy_ref,
           a.state_id as policy_state
    from repositories as r
    join active as a on (a.platform, a.host, a.owner) = (r.platform, r.host, r.owner)
    join repository_names as named on named.repository_id = r.repository_id
    join policy_state_waivers as w on w.state_id = a.state_id and w.repository = named.name
    where w.expires > (select day from evaluation_date)
    order by r.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.expires desc,
             a.source, a.path, a.ref
), requirements as materialized (
    select q.*,
           exists (
               select 1 from repository_current_attestations as a
               where a.repository_id = q.repository_id and a.execution_points @> array['check']
           ) as evidenced,
           w.reason as waiver_reason, w.expires as waiver_expires
    from strictest as q
    left join waivers as w using (repository_id, rule_set_source, rule_set_path, rule_set_id)
)
