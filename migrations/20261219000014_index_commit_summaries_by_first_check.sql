-- no-transaction
create index concurrently commit_summaries_first_check_idx
    on commit_summaries (repository, first_check_at) where first_check_at is not null;
