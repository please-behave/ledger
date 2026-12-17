-- Requires the CTEs of `report_scope.sql`: the number of visible repositories in scope.
counted as (
    select count(*) as repositories from scoped
)
select repositories from counted
