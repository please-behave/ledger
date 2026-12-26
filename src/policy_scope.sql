-- Requires the CTEs of `policy_members.sql`. The assignments that apply to each member of a class.
scoped as (
    select m.repository_id, g.rule_set_source, g.rule_set_path, g.rule_set_id,
           m.source, m.path, m.ref, m.state_id, g.position
    from members as m
    join policy_state_assignment_classes as ac
      on (ac.state_id, ac.class_id) = (m.state_id, m.class_id)
    join policy_state_assignments as g
      on (g.state_id, g.position) = (ac.state_id, ac.position)
)
