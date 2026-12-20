set local lock_timeout = '1s';

alter table attestations validate constraint attestations_ci_run_url_check;
