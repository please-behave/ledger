set local lock_timeout = '1s';

-- Existing rows acquire a null context, so no scan is needed.
alter table attestations
    add column context text,
    add constraint attestations_context_length
        check (char_length(context) between 1 and 128) not valid;
