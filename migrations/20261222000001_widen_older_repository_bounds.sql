set local lock_timeout = '1s';

alter table repository_current_rule_set_completeness
    drop constraint repository_current_rule_set_completeness_repository_check;
alter table repository_current_rule_set_completeness
    add constraint repository_current_rule_set_completeness_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table repository_policy_requirements drop constraint repository_policy_requirements_repository_check;
alter table repository_policy_requirements add constraint repository_policy_requirements_repository_check
    check (char_length(repository) between 1 and 2048) not valid;

alter table repository_policy_summaries drop constraint repository_policy_summaries_repository_check;
alter table repository_policy_summaries add constraint repository_policy_summaries_repository_check
    check (char_length(repository) between 1 and 2048) not valid;
