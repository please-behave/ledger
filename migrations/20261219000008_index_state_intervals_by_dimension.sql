-- no-transaction
create index concurrently repository_state_intervals_dimension_idx
    on repository_state_intervals (repository, dimension, coalesce(rule_set_source, ''), coalesce(rule_set_path, ''), coalesce(rule_set_id, ''), valid_from desc, id desc);
