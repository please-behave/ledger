-- no-transaction
create index concurrently policy_class_values_value_idx
    on policy_class_values (value, source, path, ref, version_key, class_id);
