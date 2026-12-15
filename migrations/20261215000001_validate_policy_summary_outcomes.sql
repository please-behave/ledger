set local lock_timeout = '1s';

alter table repository_policy_summaries validate constraint repository_policy_summaries_outcome_waived_check;
