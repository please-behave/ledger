-- Requires the CTEs of `report_scope.sql` and `report_series.sql`. The lenient and ignored
-- monitoring intervals and the waived intervals of each counted Rule Set of the repositories in
-- scope that intersect the period, newest first. A monitoring interval begins with a `set` event
-- and ends with the next event of its repository. A waived interval carries the waiver that applied
-- when it began: of the waivers for its repository and Rule Set in the states of the policies its
-- owner bound that were registered by then and had not expired, the one that expires last, as the
-- evaluation chooses it.
history as (
    select s.repository_id,
           (select min(h.valid_from) from repository_state_intervals as h
            where h.repository_id = s.repository_id) as began
    from scoped as s
), monitoring as (
    select id, repository_id, event, mode, note, actor_id, actor_name, occurred_at as valid_from,
           valid_until
    from monitoring_events
), waivers as (
    select distinct on (i.id) i.id, w.reason, w.expires,
           policy_source_shown(p.repository_id, bound.source, policy.visible) as source,
           p.path, p.ref, p.version, p.id as registration, p.commit_sha, p.registered_at,
           -- The sender is the repository of the policy under its name at that time.
           case when policy.visible or lower(p.sender) <> lower(p.source) then p.sender
                else bound.source end as sender
    from rule_set_intervals as i
    join repository_names as named on named.repository_id = i.repository_id
    join policy_state_waivers as w
      on w.repository = named.name
     and (w.rule_set_source, w.rule_set_path, w.rule_set_id)
         = (i.rule_set_source, i.rule_set_path, i.rule_set_id)
     and w.expires > i.valid_from::date
    join policy_states as p on p.id = w.state_id and p.registered_at <= i.valid_from
    join scoped on scoped.repository_id = i.repository_id
    cross join lateral (
        select b.source
        from policy_binding_events as b
        where (b.platform, b.host, b.owner) = (scoped.platform, scoped.host, scoped.owner)
          and (b.repository_id, b.path, b.ref) = (p.repository_id, p.path, p.ref)
          and b.event = 'bound'
        order by b.occurred_at > i.valid_from, b.id desc
        limit 1
    ) as bound
    cross join lateral (
        select p.repository_id in (select repository_id from visible) as visible
    ) as policy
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
    from rule_set_intervals as i
    join history as h on h.repository_id = i.repository_id
    left join waivers as w on w.id = i.id
    where i.outcome = 'waived'
)
select kind, scoped.repository, rule_set_source, rule_set_path, rule_set_id,
       to_char(valid_from at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as start,
       to_char(valid_until at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as "end",
       history_start, note, actor_id, actor_name, reason, expires::text as expires,
       policy_source, policy_path, policy_ref, policy_version,
       policy_state::text as policy_registration, policy_commit,
       to_char(policy_registered_at at time zone 'utc', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')
           as policy_registered_at,
       sender
from exemptions join scoped using (repository_id)
where valid_from < (select ends from period)
  and (valid_until is null or valid_until > (select starts from period))
order by valid_from desc, source_order, id desc
