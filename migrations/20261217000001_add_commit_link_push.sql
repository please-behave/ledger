set local lock_timeout = '1s';

alter table commit_links add column push_id bigint;
alter table commit_links add constraint commit_links_push_id_fkey
    foreign key (push_id) references pushes (id) not valid;
