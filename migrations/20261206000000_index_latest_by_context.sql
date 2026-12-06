-- no-transaction
create index concurrently attestations_latest_context_idx
    on attestations (repository, execution_points, context nulls first, received_at desc, id desc)
    where commit_sha is not null;
