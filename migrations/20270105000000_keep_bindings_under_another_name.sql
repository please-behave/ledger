-- Until now each name of a repository had bindings of its own. Whoever noticed a new name bound the
-- policy under it and unbound it under the former one, which from now on would unbind the policy.
-- Such a policy stays bound, from the time of the last event on.
with latest as (
    select distinct on (platform, host, owner, repository_id, path, ref, source) *
    from policy_binding_events
    order by platform, host, owner, repository_id, path, ref, source, id desc
), last as (
    select distinct on (platform, host, owner, repository_id, path, ref) *
    from latest
    order by platform, host, owner, repository_id, path, ref, id desc
), bound as (
    select distinct on (platform, host, owner, repository_id, path, ref) *
    from latest
    where event = 'bound'
    order by platform, host, owner, repository_id, path, ref, id desc
)
insert into policy_binding_events
    (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at,
     repository_id)
select b.platform, b.host, b.owner, b.source, b.path, b.ref, 'bound', b.actor_id, b.actor_name,
       l.occurred_at, b.repository_id
from bound as b
join last as l using (platform, host, owner, repository_id, path, ref)
where l.event = 'unbound'
order by l.id;
