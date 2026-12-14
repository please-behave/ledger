-- no-transaction
create index concurrently attestation_results_attestation_rule_identity_idx
    on attestation_results (attestation_id, rule_source, rule_path, rule_local_id);
