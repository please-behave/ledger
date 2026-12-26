-- A viewer who cannot see the repository of a policy must not learn that it has a new name. They read
-- the name that the policy was bound under, which the binding shows them anyway, and find the policy
-- by that name alone. Whoever sees the repository reads its current name and finds the policy by each
-- name that leads to it.
create function policy_source_shown(repository bigint, bound_as text, visible boolean) returns text
language sql stable as $$
    select case when visible then repository_name(repository) else bound_as end
$$;

create function policy_source_named(
    given text, repository bigint, bound_as text, visible boolean) returns boolean
language sql stable as $$
    select case
        when visible then coalesce(
            repository = (select repository_id from repository_names where name = given), false)
        else bound_as = given
    end
$$;
