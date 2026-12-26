-- A policy and a binding belong to a repository (why:DEC-0081). `source` stays the name they were
-- received with. Instances of the release before write no identity, so triggers fill it.
set local lock_timeout = '1s';

create function repository_name(identity bigint) returns text
language sql stable as $$
    select name from repositories where id = identity
$$;

create function identify_policy() returns trigger
language plpgsql as $$
begin
    new.repository_id := identify_repository(lower(new.source collate pg_catalog."pg_c_utf8"));
    return new;
end
$$;

alter table policy_states add column repository_id bigint references repositories (id);
create trigger policy_states_repository before insert on policy_states
    for each row when (new.repository_id is null) execute function identify_policy();

alter table policy_binding_events add column repository_id bigint references repositories (id);
create trigger policy_binding_events_repository before insert on policy_binding_events
    for each row when (new.repository_id is null) execute function identify_policy();

-- An instance of the release before that merges an unverified repository into a registered one leads
-- its name there and deletes it, without knowing of its policies and bindings.
create function hand_over_policies() returns trigger
language plpgsql as $$
declare
    known bigint;
begin
    select repository_id into known from repository_names where name = old.name;
    update policy_states set repository_id = known where repository_id = old.id;
    update policy_binding_events set repository_id = known where repository_id = old.id;
    return old;
end
$$;
create trigger repositories_policies before delete on repositories
    for each row execute function hand_over_policies();
