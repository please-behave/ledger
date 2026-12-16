-- no-transaction
create index concurrently rule_result_totals_rule_idx
    on rule_result_totals (rule_source, rule_path, rule_local_id, rule_version, execution_point);
