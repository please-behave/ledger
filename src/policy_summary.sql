-- Requires the CTEs of `policy_scope.sql`, `policy_assignment_state.sql` and `policy_outcome.sql`
-- for the visible repositories of one owner: the bound policies at their highest versions with
-- their classes and the member count of each, for an attribute class also the number of
-- repositories it could select whose properties are unknown, and each assignment with the stage
-- in force, the repositories in its scope, the outcomes against it and the readiness for its next
-- stage.
-- The counts are materialized so that each is computed once for all assignments instead of once
-- per bound policy, and the repositories in scope are made distinct by hashing instead of sorting.
scope_counts as materialized (
    select policy_source, policy_path, policy_ref, assignment, count(*) as repositories
    from (
        select distinct policy_source, policy_path, policy_ref, assignment, repository
        from assignment_stages
    ) as s
    group by policy_source, policy_path, policy_ref, assignment
), outcome_counts as materialized (
    select policy_source, policy_path, policy_ref, assignment,
           count(*) filter (where outcome = 'no_evidence') as no_evidence,
           count(*) filter (where outcome = 'missing') as missing,
           count(*) filter (where outcome = 'outdated') as outdated,
           count(*) filter (where outcome = 'failing') as failing,
           count(*) filter (where outcome = 'waived') as waived,
           count(*) filter (where outcome = 'met') as met
    from evaluated
    group by policy_source, policy_path, policy_ref, assignment
), unknown_properties as (
    select count(*) as repositories
    from repositories as r
    join repository_properties as p
      on (p.platform, p.host, p.owner, p.name) = (r.platform, r.host, r.owner, r.name)
    where not r.archived and not r.fork and p.coverage = 'unknown'
), readiness as materialized (
    select policy_source, policy_path, policy_ref, assignment,
           count(*) filter (where ready) as ready, count(*) filter (where not ready) as not_ready
    from upcoming_readiness
    group by policy_source, policy_path, policy_ref, assignment
)
select coalesce(jsonb_agg(jsonb_build_object(
    'source', a.source, 'path', a.path, 'ref', a.ref, 'version', a.version,
    'classes', (
        select coalesce(jsonb_agg(jsonb_build_object(
            'id', c.class_id, 'type', c.type,
            'members', (
                select count(*) from members as m
                where (m.source, m.path, m.ref, m.version_key, m.class_id)
                      = (c.source, c.path, c.ref, c.version_key, c.class_id)
            )
        ) || case when c.type = 'attribute' then jsonb_build_object(
            'unknown', (select repositories from unknown_properties)) else '{}'::jsonb end
        order by c.class_id), '[]'::jsonb)
        from policy_classes as c
        where (c.source, c.path, c.ref, c.version_key) = (a.source, a.path, a.ref, a.version_key)
    ),
    'assignments', (
        select coalesce(jsonb_agg(jsonb_build_object(
            'position', g.position,
            'set', jsonb_build_object('source', g.rule_set_source, 'path', g.rule_set_path, 'id', g.rule_set_id),
            'classes', (
                select coalesce(jsonb_agg(ac.class_id order by ac.class_id), '[]'::jsonb)
                from policy_assignment_classes as ac
                where (ac.source, ac.path, ac.ref, ac.version_key, ac.position)
                      = (g.source, g.path, g.ref, g.version_key, g.position)
            ),
            'stage', case when current_stage.stage_date is not null then jsonb_build_object(
                'date', current_stage.stage_date::text, 'minimum_version', current_stage.minimum_version) end,
            'repositories', coalesce(sc.repositories, 0),
            'outcomes', case when current_stage.stage_date is not null then jsonb_build_object(
                'no_evidence', coalesce(oc.no_evidence, 0), 'missing', coalesce(oc.missing, 0),
                'outdated', coalesce(oc.outdated, 0), 'failing', coalesce(oc.failing, 0),
                'waived', coalesce(oc.waived, 0), 'met', coalesce(oc.met, 0)) end,
            'next', case when next_stage.stage_date is not null then jsonb_build_object(
                'date', next_stage.stage_date::text, 'minimum_version', next_stage.minimum_version,
                'ready', coalesce(r.ready, 0), 'not_ready', coalesce(r.not_ready, 0)) end
        ) order by g.position), '[]'::jsonb)
        from policy_assignments as g
        left join lateral (
            select t.stage_date, t.minimum_version
            from policy_assignment_stages as t
            where (t.source, t.path, t.ref, t.version_key, t.position)
                  = (g.source, g.path, g.ref, g.version_key, g.position)
              and t.stage_date <= (select day from assignment_today)
            order by t.stage_date desc
            limit 1
        ) as current_stage on true
        left join lateral (
            select t.stage_date, t.minimum_version
            from policy_assignment_stages as t
            where (t.source, t.path, t.ref, t.version_key, t.position)
                  = (g.source, g.path, g.ref, g.version_key, g.position)
              and t.stage_date > (select day from assignment_today)
            order by t.stage_date
            limit 1
        ) as next_stage on true
        left join scope_counts as sc
          on (sc.policy_source, sc.policy_path, sc.policy_ref, sc.assignment) = (g.source, g.path, g.ref, g.position)
        left join outcome_counts as oc
          on (oc.policy_source, oc.policy_path, oc.policy_ref, oc.assignment) = (g.source, g.path, g.ref, g.position)
        left join readiness as r
          on (r.policy_source, r.policy_path, r.policy_ref, r.assignment) = (g.source, g.path, g.ref, g.position)
        where (g.source, g.path, g.ref, g.version_key) = (a.source, a.path, a.ref, a.version_key)
    )
) order by a.source, a.path, a.ref), '[]'::jsonb)
from active as a
