set local lock_timeout = '1s';

insert into repository_monitoring_events
    (repository, event, mode, note, actor_id, actor_name, occurred_at)
select current.repository, 'set', current.mode, current.note, current.set_by,
       current.set_by_name, current.set_at
from repository_monitoring as current
where not exists (
    select 1 from repository_monitoring_events as event
    where event.repository = current.repository
);
