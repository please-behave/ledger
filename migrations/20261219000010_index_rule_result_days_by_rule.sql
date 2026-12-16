-- no-transaction
create index concurrently rule_result_days_rule_idx
    on rule_result_days (rule_source, rule_path, rule_local_id, rule_version, execution_point);
