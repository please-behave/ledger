-- no-transaction
create index concurrently attestations_repository_context_recent_idx
    on attestations (repository, context nulls first, received_at desc, id desc)
    include (execution_points);
