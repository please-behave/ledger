-- no-transaction
create index concurrently repository_state_intervals_repository_time_idx
    on repository_state_intervals (repository, valid_from);
