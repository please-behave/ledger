set local lock_timeout = '1s';

alter table repository_state_intervals drop constraint repository_state_intervals_repository_check;
alter table repository_state_intervals add constraint repository_state_intervals_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table rule_result_days drop constraint rule_result_days_repository_check;
alter table rule_result_days add constraint rule_result_days_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table rule_result_totals drop constraint rule_result_totals_repository_check;
alter table rule_result_totals add constraint rule_result_totals_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table commit_summaries drop constraint commit_summaries_repository_check;
alter table commit_summaries add constraint commit_summaries_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table commit_summary_runs drop constraint commit_summary_runs_repository_check;
alter table commit_summary_runs add constraint commit_summary_runs_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table rule_set_versions_seen drop constraint rule_set_versions_seen_repository_check;
alter table rule_set_versions_seen add constraint rule_set_versions_seen_repository_check
    check (char_length(repository) between 1 and 2048) not valid;
