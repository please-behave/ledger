-- no-transaction
create index concurrently repository_state_intervals_rule_set_idx
    on repository_state_intervals (repository, coalesce(rule_set_source, ''), coalesce(rule_set_path, ''), coalesce(rule_set_id, ''), valid_from desc, id desc)
    include (rule_set_source, rule_set_path, rule_set_id, outcome)
    where dimension = 'rule_set';
