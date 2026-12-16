-- no-transaction
create index concurrently rule_result_days_day_idx
    on rule_result_days (day, repository);
