-- no-transaction
create index concurrently commit_links_commit_idx on commit_links (repository, commit_sha, id);
