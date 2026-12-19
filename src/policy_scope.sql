-- Requires the CTEs of `policy_members.sql`. The assignments that apply to each member of a class.
scoped as (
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
