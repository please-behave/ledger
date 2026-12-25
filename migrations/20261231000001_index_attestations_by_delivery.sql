-- no-transaction
create unique index concurrently attestations_delivery_idx on attestations (delivery_id)
    where delivery_id is not null;
