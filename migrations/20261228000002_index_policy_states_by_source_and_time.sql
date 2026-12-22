-- no-transaction
create index concurrently policy_states_source_time_idx
    on policy_states (source, path, ref, registered_at desc, id desc)
    where became_current;
