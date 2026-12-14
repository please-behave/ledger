-- no-transaction
create index concurrently deployment_events_repository_recent_idx
    on deployment_events (repository, received_at desc, id desc);
