-- Requires the CTEs of `policy_scope.sql`, `policy_assignment_state.sql` and `policy_outcome.sql`
-- for the visible repositories of one owner: the bound policies at their current states with
-- their classes and the member count of each, for an attribute class also the number of
-- repositories it could select whose properties are unknown, and each assignment with the stage
-- in force, the repositories in its scope, the outcomes against it and the readiness for its next
-- stage.
-- The counts are materialized so that each is computed once for all assignments instead of once
-- per bound policy.
outcome_counts as materialized (
    select policy_state, assignment,
           count(*) filter (where outcome = 'no_evidence') as no_evidence,
           count(*) filter (where outcome = 'missing') as missing,
           count(*) filter (where outcome = 'outdated') as outdated,
           count(*) filter (where outcome = 'failing') as failing,
           count(*) filter (where outcome = 'waived') as waived,
           count(*) filter (where outcome = 'met') as met
    from evaluated
    group by policy_state, assignment
), unknown_properties as (
    select count(*) as repositories
    from repositories as r
    join repository_properties as p
      on p.repository_id = r.repository_id
    where not r.archived and not r.fork and p.coverage = 'unknown'
), readiness as materialized (
    select policy_state, assignment,
           count(*) filter (where ready) as ready, count(*) filter (where not ready) as not_ready
    from upcoming_readiness
    group by policy_state, assignment
)
select coalesce(jsonb_agg(jsonb_build_object(
    'source', shown.source, 'path', a.path, 'ref', a.ref, 'version', p.version,
    'registration', p.id::text, 'commit', p.commit_sha,
    'registered_at', to_char(p.registered_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
    'classes', (
        select coalesce(jsonb_agg(jsonb_build_object(
            'id', c.class_id, 'type', c.type,
            'members', (
                select count(*) from members as m
                where (m.state_id, m.class_id) = (c.state_id, c.class_id)
            )
        ) || case when c.type = 'attribute' then jsonb_build_object(
            'unknown', (select repositories from unknown_properties)) else '{}'::jsonb end
        order by c.class_id), '[]'::jsonb)
        from policy_state_classes as c
        where c.state_id = a.state_id
    ),
    'assignments', (
        select coalesce(jsonb_agg(jsonb_build_object(
            'position', g.position,
            'set', jsonb_build_object('source', g.rule_set_source, 'path', g.rule_set_path, 'id', g.rule_set_id),
            'classes', (
                select coalesce(jsonb_agg(ac.class_id order by ac.class_id), '[]'::jsonb)
                from policy_state_assignment_classes as ac
                where (ac.state_id, ac.position) = (g.state_id, g.position)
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
        from policy_state_assignments as g
        left join lateral (
            select t.stage_date, t.minimum_version
            from policy_state_assignment_stages as t
            where (t.state_id, t.position) = (g.state_id, g.position)
              and t.stage_date <= (select day from assignment_today)
            order by t.stage_date desc
            limit 1
        ) as current_stage on true
        left join lateral (
            select t.stage_date, t.minimum_version
            from policy_state_assignment_stages as t
            where (t.state_id, t.position) = (g.state_id, g.position)
              and t.stage_date > (select day from assignment_today)
            order by t.stage_date
            limit 1
        ) as next_stage on true
        left join stage_days as sc
          on (sc.policy_state, sc.assignment) = (a.state_id, g.position)
        left join outcome_counts as oc
          on (oc.policy_state, oc.assignment) = (a.state_id, g.position)
        left join readiness as r
          on (r.policy_state, r.assignment) = (a.state_id, g.position)
        where g.state_id = a.state_id
    )
) order by shown.source, a.path, a.ref, a.state_id), '[]'::jsonb)
from active as a
join policy_states as p on p.id = a.state_id
cross join lateral (
    select policy_source_shown(
        p.repository_id, a.source, p.repository_id in (select repository_id from visible)) as source
) as shown
