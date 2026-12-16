-- no-transaction
create index concurrently push_commits_commit_idx on push_commits (repository, commit_sha);
