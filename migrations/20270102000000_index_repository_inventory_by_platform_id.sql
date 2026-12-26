-- no-transaction
create index concurrently repository_inventory_platform_id_idx
    on repository_inventory (platform_id, host, platform)
    where platform_id is not null and gone_at is null;
