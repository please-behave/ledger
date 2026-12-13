-- no-transaction
create index concurrently repository_property_history_repository_time_idx
    on repository_property_history (platform, host, owner, name, observed_at desc, id desc);
