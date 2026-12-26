sets as (
    select distinct repository_id, rule_set_source, rule_set_path, rule_set_id from scoped
), future as (
    select distinct s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id, t.stage_date
    from scoped as s
    join policy_state_assignment_stages as t
      on (t.state_id, t.position) = (s.state_id, s.position)
    where t.stage_date > statement_timestamp()::date
), effective as (
    select f.*, merged.minimum_version, merged.minimum_version_key
    from future as f
    cross join lateral (
        select t.minimum_version, t.minimum_version_key
        from (
            select distinct state_id, position
            from scoped as s
            where (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                  = (f.repository_id, f.rule_set_source, f.rule_set_path, f.rule_set_id)
        ) as a
        cross join lateral (
            select minimum_version, minimum_version_key
            from policy_state_assignment_stages as u
            where (u.state_id, u.position) = (a.state_id, a.position)
              and u.stage_date <= f.stage_date
            order by u.stage_date desc
            limit 1
        ) as t
        order by t.minimum_version_key desc
        limit 1
    ) as merged
), announced as (
    select e.*
    from (
        select e.*, q.minimum_version_key as in_force_key,
               max(e.minimum_version_key) over (
                   partition by e.repository_id, e.rule_set_source, e.rule_set_path, e.rule_set_id
                   order by e.stage_date rows between unbounded preceding and 1 preceding
               ) as earlier_key
        from effective as e
        left join requirements as q
          on (q.repository_id, q.rule_set_source, q.rule_set_path, q.rule_set_id)
             = (e.repository_id, e.rule_set_source, e.rule_set_path, e.rule_set_id)
    ) as e
    where e.minimum_version_key > coalesce(e.earlier_key, e.in_force_key, array[-1::numeric])
), announced_readiness as (
    select a.*,
           exists (
               select 1 from repository_current_attestations as t
               where t.repository_id = a.repository_id and t.execution_points @> array['check']
           ) and exists (
               select 1
               from repository_current_rule_set_completeness as c
               where c.repository_id = a.repository_id
                 and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
                     = (a.rule_set_source, a.rule_set_path, a.rule_set_id)
                 and c.registered and c.complete
                 and array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                           coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)]
                     >= a.minimum_version_key
           ) as ready
    from announced as a
), waiver_readiness as (
    select w.*,
           merged.minimum_version_key is null or (
               exists (
                   select 1 from repository_current_attestations as t
                   where t.repository_id = w.repository_id and t.execution_points @> array['check']
               ) and exists (
                   select 1
                   from repository_current_rule_set_completeness as c
                   where c.repository_id = w.repository_id
                     and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
                         = (w.rule_set_source, w.rule_set_path, w.rule_set_id)
                     and c.registered and c.complete
                     and array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                               coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)]
                         >= merged.minimum_version_key
               )
           ) as ready
    from waivers as w
    left join lateral (
        select t.minimum_version_key
        from (
            select distinct state_id, position
            from scoped as s
            where (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                  = (w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
        ) as a
        cross join lateral (
            select minimum_version_key
            from policy_state_assignment_stages as u
            where (u.state_id, u.position) = (a.state_id, a.position)
              and u.stage_date <= w.expires
            order by u.stage_date desc
            limit 1
        ) as t
        order by t.minimum_version_key desc
        limit 1
    ) as merged on true
), detail as (
select coalesce(jsonb_agg(jsonb_build_object(
    'set', jsonb_build_object('source', s.rule_set_source, 'path', s.rule_set_path, 'id', s.rule_set_id),
    'minimum', case when e.outcome is not null then jsonb_build_object(
        'version', e.minimum_version, 'date', e.stage_date::text,
        'policy', jsonb_build_object('source', policy_source_shown(
                                         m.repository_id, e.policy_source,
                                         m.repository_id in (select repository_id from visible)),
                                     'path', e.policy_path,
                                     'ref', e.policy_ref, 'version', m.version,
                                     'registration', m.id::text, 'commit', m.commit_sha,
                                     'registered_at', to_char(m.registered_at at time zone 'utc',
                                                              'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')),
        'assignment', e.assignment) end,
    'bound_version', e.bound_version,
    'outcome', e.outcome,
    'since', to_char(since.valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
    'non_passing_members', coalesce(e.non_passing_members, '[]'::jsonb),
    'waiver', case when w.repository_id is not null then jsonb_build_object(
        'reason', w.reason, 'expires', w.expires::text,
        'policy', jsonb_build_object('source', policy_source_shown(
                                         x.repository_id, w.policy_source,
                                         x.repository_id in (select repository_id from visible)),
                                     'path', w.policy_path,
                                     'ref', w.policy_ref, 'version', x.version,
                                     'registration', x.id::text, 'commit', x.commit_sha,
                                     'registered_at', to_char(x.registered_at at time zone 'utc',
                                                              'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')),
        'ready', w.ready) end,
    'announced', coalesce((
        select jsonb_agg(jsonb_build_object(
            'date', a.stage_date::text, 'minimum_version', a.minimum_version, 'ready', a.ready
        ) order by a.stage_date)
        from announced_readiness as a
        where (a.repository_id, a.rule_set_source, a.rule_set_path, a.rule_set_id)
              = (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
    ), '[]'::jsonb)
) order by s.rule_set_source, s.rule_set_path, s.rule_set_id), '[]'::jsonb) as sets
from sets as s
left join evaluated as e
  on (e.repository_id, e.rule_set_source, e.rule_set_path, e.rule_set_id)
     = (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
left join waiver_readiness as w
  on (w.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id)
     = (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
left join policy_states as m on m.id = e.policy_state
left join policy_states as x on x.id = w.policy_state
-- The interval in force is the newest one of the Rule Set that has begun. It dates the outcome only
-- when it records the same one, which it does not before the history began.
left join lateral (
    select i.valid_from
    from (
        select i.valid_from, i.outcome
        from repository_state_intervals as i
        where i.repository_id = s.repository_id
          and i.dimension = 'rule_set'
          and coalesce(i.rule_set_source, '') = s.rule_set_source
          and coalesce(i.rule_set_path, '') = s.rule_set_path
          and coalesce(i.rule_set_id, '') = s.rule_set_id
          and i.valid_from <= statement_timestamp()
        order by i.valid_from desc, i.id desc
        limit 1
    ) as i
    where i.outcome = e.outcome
) as since on true
)
-- The newest check attestation is selected as the overview selects it, in the statement of the
-- outcomes, so that both come from one snapshot. An archived repository has none.
select case when exists (select 1 from repositories) then (select sets from detail) end as sets,
       latest_check.attestation_id::text as check_id, latest_check.commit_sha as check_commit,
       latest_check.overall as check_overall, latest_check.received_at as check_received_at
from (select 1) as one
left join lateral (
    select t.attestation_id, t.commit_sha, t.overall, t.received_at
    from repository_current_attestations as t
    where t.repository_id in (select repository_id from repositories where not archived)
      and t.execution_points @> array['check']
    order by t.received_at desc, t.attestation_id desc
    limit 1
) as latest_check on true
