set local lock_timeout = '1s';

alter table attestations add column delivery_id uuid;
alter table pushes add column delivery_id uuid;
