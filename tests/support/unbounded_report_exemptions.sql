-- Requires the CTEs of `report_scope.sql`. The lenient and ignored monitoring intervals and the
-- waived intervals of each counted Rule Set of the repositories in scope that intersect the period,
-- newest first. A monitoring interval begins with a `set` event and ends with the next event of its
-- repository. A waived interval carries the waiver that applied when it began: of the waivers for
-- its repository and Rule Set in the policy versions registered by then that had not expired, the
-- one that expires last, as the evaluation chooses it.
history as (
    select s.repository_id,
           (select min(h.valid_from) from repository_state_intervals as h
            where h.repository_id = s.repository_id) as began
    from scoped as s
), monitoring as (
    select e.id, e.repository_id, e.event, e.mode, e.note, e.actor_id, e.actor_name,
           e.occurred_at as valid_from,
           lead(e.occurred_at) over (partition by e.repository_id order by e.occurred_at, e.id)
               as valid_until
    from scoped as s
    join repository_monitoring_events as e on e.repository_id = s.repository_id
), waived as (
    select i.id, i.repository_id, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome,
           i.valid_from,
           lead(i.valid_from) over (
               partition by i.repository_id, i.rule_set_source, i.rule_set_path, i.rule_set_id
               order by i.valid_from, i.id) as valid_until
    from scoped as s
    join repository_state_intervals as i on i.repository_id = s.repository_id
    where i.dimension = 'rule_set'
      and i.valid_from <= now()
      and ($3 in ('selection', 'repository')
           or (i.rule_set_source, i.rule_set_path, i.rule_set_id) in (select * from scoped_sets))
), waivers as (
    select distinct on (i.id) i.id, w.reason, w.expires, p.source, p.path, p.ref, p.version,
           p.id as registration, p.commit_sha, p.registered_at, p.sender
    from waived as i
    join repository_names as named on named.repository_id = i.repository_id
    join policy_state_waivers as w
      on w.repository = named.name
     and (w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (i.rule_set_source, i.rule_set_path, i.rule_set_id)
     and w.expires > (i.valid_from at time zone 'utc')::date
    join policy_states as p on p.id = w.state_id and p.registered_at <= i.valid_from
    where i.outcome = 'waived'
      and i.valid_from < (select ends from period)
      and (i.valid_until is null or i.valid_until > (select starts from period))
    order by i.id, w.expires desc, p.registered_at desc, p.id desc
), exemptions as (
    select m.mode as kind, m.repository_id, null::text as rule_set_source,
           null::text as rule_set_path, null::text as rule_set_id, m.valid_from, m.valid_until,
           false as history_start, m.note, m.actor_id, m.actor_name, null::text as reason,
           null::date as expires, null::text as policy_source, null::text as policy_path,
           null::text as policy_ref, null::text as policy_version,
           null::bigint as policy_state, null::text as policy_commit,
           null::timestamptz as policy_registered_at, null::text as sender, m.id,
           0 as source_order
    from monitoring as m
    where m.event = 'set'
    union all
    select 'waived', i.repository_id, i.rule_set_source, i.rule_set_path, i.rule_set_id,
           i.valid_from, i.valid_until, i.valid_from = h.began, null, null, null, w.reason,
           w.expires, w.source, w.path, w.ref, w.version, w.registration, w.commit_sha,
           w.registered_at, w.sender, i.id, 1
    from waived as i
    join history as h on h.repository_id = i.repository_id
    left join waivers as w on w.id = i.id
    where i.outcome = 'waived'
)
select kind, (select name from repositories where id = repository_id) as repository, rule_set_source, rule_set_path, rule_set_id,
       to_char(valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as start,
       to_char(valid_until at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as "end",
       history_start, note, actor_id, actor_name, reason, expires::text as expires,
       policy_source, policy_path, policy_ref, policy_version,
       policy_state::text as policy_registration, policy_commit,
       to_char(policy_registered_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           as policy_registered_at,
       sender
from exemptions
where valid_from < (select ends from period)
  and (valid_until is null or valid_until > (select starts from period))
order by valid_from desc, source_order, id desc
