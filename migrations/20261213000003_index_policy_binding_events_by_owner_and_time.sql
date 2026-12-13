-- no-transaction
create index concurrently policy_binding_events_owner_time_idx
    on policy_binding_events (platform, host, owner, occurred_at desc, id desc);
