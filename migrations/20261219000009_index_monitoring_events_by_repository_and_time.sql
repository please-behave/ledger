-- no-transaction
create index concurrently repository_monitoring_events_repository_time_idx
    on repository_monitoring_events (repository, occurred_at desc, id desc);
