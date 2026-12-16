set local lock_timeout = '1s';

alter table attestation_results validate constraint attestation_results_duration_ms_check;
