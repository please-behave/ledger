-- no-transaction
create index concurrently repository_state_intervals_status_idx
    on repository_state_intervals (repository, valid_from desc, id desc) include (outcome, step)
    where dimension = 'status';
