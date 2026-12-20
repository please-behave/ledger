set local lock_timeout = '1s';

alter table attestations add column ci_run_url text;
alter table attestations add constraint attestations_ci_run_url_check
    check (char_length(ci_run_url) between 1 and 2048) not valid;
