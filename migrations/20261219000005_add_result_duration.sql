set local lock_timeout = '1s';

alter table attestation_results add column duration_ms integer;
alter table attestation_results add constraint attestation_results_duration_ms_check
    check (duration_ms between 0 and 86400000) not valid;
