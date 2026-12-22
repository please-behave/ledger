-- no-transaction
create index concurrently policy_states_source_idx
    on policy_states (source, path, ref, id desc);
