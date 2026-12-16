-- no-transaction
create index concurrently attestations_run_idx on attestations (run_id) where run_id is not null;
