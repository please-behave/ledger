-- no-transaction
create index concurrently repository_access_users_user_idx
    on repository_access_users (user_id, platform, host, owner, name);
