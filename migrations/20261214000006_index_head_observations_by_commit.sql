-- no-transaction
create index concurrently repository_head_observations_commit_idx
    on repository_head_observations (repository, commit_sha);
