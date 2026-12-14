-- no-transaction
create index concurrently attestation_results_attestation_status_idx
    on attestation_results (attestation_id, status);
