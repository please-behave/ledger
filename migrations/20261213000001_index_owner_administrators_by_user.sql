-- no-transaction
create index concurrently owner_administrator_users_by_user_idx
    on owner_administrator_users (platform, host, user_id, owner);
