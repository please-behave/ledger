-- The codes of the end-of-day rows of `repository_days`, the one place that maps them to the names
-- of the state intervals, the monitoring events and the report contracts, and the one place that
-- derives the state of a repository from them.
state_codes (name, code) as (
    values ('never_integrated', 0::smallint), ('unknown', 1::smallint), ('current', 2::smallint),
           ('pending', 3::smallint), ('overdue', 4::smallint)
), verdict_codes (name, code) as (
    values ('PASS', 0::smallint), ('FAIL', 1::smallint), ('ERROR', 2::smallint)
), mode_codes (name, code) as (
    values ('lenient', 0::smallint), ('ignored', 1::smallint)
)
, repository_states (state, verdict, monitoring, unmet, name) as (
    -- The state of a repository at the end of a day from the codes of its row and whether a
    -- required Rule Set is failing, outdated or missing, checked in the order of REQ-0144. A
    -- repository without a status has no state.
    select s.code, v.code, m.code, u.unmet,
           case
               when m.code = 1 then 'exempt'
               when u.unmet or v.code in (1, 2) then 'to_fix'
               when s.code in (0, 1) then 'not_checked'
               when s.code = 4 and m.code = 0 then 'in_order'
               when s.code = 4 then 'not_checked'
               else 'in_order'
           end
    from state_codes as s
    cross join (select code from verdict_codes union all select null) as v
    cross join (select code from mode_codes union all select null) as m
    cross join (values (true), (false)) as u (unmet)
)
