-- no-transaction
create index concurrently policy_state_class_values_value_idx
    on policy_state_class_values (value, state_id, class_id);
