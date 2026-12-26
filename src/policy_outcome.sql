-- Requires the CTE `requirements`: per repository and Rule Set the strictest minimum in force
-- (minimum_version_key), whether the repository has check evidence, and the reason and expiry date
-- of the waiver in force (waiver_reason, waiver_expires), which are null without one.
evaluated as materialized (
    select q.*, bound.version as bound_version, coalesce(bound.non_passing_members, '[]'::jsonb) as non_passing_members,
           case
               when q.waiver_expires is not null then 'waived'
               when not q.evidenced then 'no_evidence'
               when bound.version is null then 'missing'
               when bound.version_key < q.minimum_version_key then 'outdated'
               when bound.registered and bound.complete then 'met'
               else 'failing'
           end as outcome
    from requirements as q
    left join lateral (
        select c.version, c.registered, c.complete, c.non_passing_members, k.version_key
        from repository_current_rule_set_completeness as c
        cross join lateral (
            select array[split_part(c.version, '.', 1)::numeric, split_part(c.version, '.', 2)::numeric,
                         coalesce(nullif(split_part(c.version, '.', 3), '')::numeric, 0)] as version_key
        ) as k
        where c.repository_id = q.repository_id
          and (c.rule_set_source, c.rule_set_path, c.rule_set_id)
              = (q.rule_set_source, q.rule_set_path, q.rule_set_id)
        order by k.version_key >= q.minimum_version_key desc, c.complete desc, k.version_key desc
        limit 1
    ) as bound on true
)
