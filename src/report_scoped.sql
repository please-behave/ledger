-- Requires the CTEs of `report_scope.sql`: the visible repositories in scope with their owner,
-- ordered by owner.
listed as (
    select platform, host, owner, repository from scoped
)
select platform, host, owner, repository from listed order by platform, host, owner
