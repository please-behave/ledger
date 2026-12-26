-- Requires the CTEs of `report_scope.sql`: the visible repositories in scope with their name and owner,
-- ordered by owner.
listed as (
    select platform, host, owner, repository_id, repository from scoped
)
select platform, host, owner, repository_id, repository from listed order by platform, host, owner
