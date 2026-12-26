-- no-transaction
create unique index concurrently repository_policy_requirement_stages_policy_state_idx
    on repository_policy_requirement_stages
        (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_state, assignment,
         stage_date);
