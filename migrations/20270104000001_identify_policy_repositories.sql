set local lock_timeout = '1s';

create temporary table policy_names on commit drop as
select lower(source collate pg_catalog."pg_c_utf8") as name from policy_states
union
select lower(source collate pg_catalog."pg_c_utf8") from policy_binding_events;

select identify_repository(name) from policy_names order by name;

-- The repositories that held a name, each from the first record or the registration under it. What
-- was registered or bound under a name belongs to the repository that held it at that time, so that
-- the viewers of one that took the name later do not see it.
create temporary table held on commit drop as
select name, repository_id,
       case when row_number() over holders = 1 then '-infinity' else since end as since,
       coalesce(lead(since) over holders, 'infinity') as until
from (
    select name, repository_id, coalesce(min(at), 'infinity') as since
    from (
        select repository as name, repository_id, received_at as at from attestations
        union all
        select repository, repository_id, received_at from pushes
        union all
        select repository, repository_id, received_at from release_facts
        union all
        select repository, repository_id, received_at from deployment_events
        union all
        select host || '/' || owner || '/' || name, repository_id, observed_at
        from repository_head_observations
        union all
        select host || '/' || owner || '/' || name, repository_id, observed_at
        from repository_property_history
        union all
        select name, id, named_at from repositories
        union all
        select name, repository_id, null from repository_names
    ) as evidence
    where name in (select name from policy_names)
    group by name, repository_id
) as holders
window holders as (partition by name order by since, repository_id);

update policy_states as p set repository_id = h.repository_id
from held as h
where p.repository_id is null
  and h.name = lower(p.source collate pg_catalog."pg_c_utf8")
  and p.registered_at >= h.since and p.registered_at < h.until;

update policy_binding_events as b set repository_id = h.repository_id
from held as h
where b.repository_id is null
  and h.name = lower(b.source collate pg_catalog."pg_c_utf8")
  and b.occurred_at >= h.since and b.occurred_at < h.until;

alter table policy_states alter column repository_id set not null;
alter table policy_binding_events alter column repository_id set not null;
