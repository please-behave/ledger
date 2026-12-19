set local lock_timeout = '1s';

alter table repository_policy_summaries add column unmet_since timestamptz;
