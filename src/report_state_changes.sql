-- Requires the CTEs of `report_compliance.sql` over the period from $7 to $8. Each visible
-- repository in scope with its state at the end of $7 and at the end of $8, null where it had no
-- state: the state of its newest derived day up to each of them.
compared as (
    select s.repository,
           (select d.name from derived as d
            where d.repository_id = s.repository_id and d.day <= $7::date
            order by d.day desc limit 1) as first_state,
           (select d.name from derived as d
            where d.repository_id = s.repository_id and d.day <= $8::date
            order by d.day desc limit 1) as last_state
    from scoped as s
)
select repository, first_state, last_state from compared
