-- no-transaction
create index concurrently policy_states_repository_time_idx
    on policy_states (repository_id, path, ref, registered_at desc, id desc)
    where became_current;
