-- no-transaction
create index concurrently commit_summaries_first_push_idx
    on commit_summaries (repository, first_push_at) where first_push_at is not null;
