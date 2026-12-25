-- no-transaction
create unique index concurrently pushes_delivery_idx on pushes (delivery_id)
    where delivery_id is not null;
