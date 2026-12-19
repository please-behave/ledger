-- Requires the CTEs of `report_scope.sql`. The runs and failures per day of the period of one rule
-- version ($10 to $13) at one execution point ($14) over the repositories in scope, with the errors
-- among the failures.
selected as (
    select d.day, sum(d.runs)::bigint as runs,
           sum(d.fail_count + d.error_count)::bigint as failures,
           sum(d.error_count)::bigint as errors
    from rule_result_days as d
    where d.repository in (select repository from scoped)
      and d.day between $7 and $8
      and (d.rule_source, d.rule_path, d.rule_local_id, d.rule_version, d.execution_point)
          = ($10, $11, $12, $13, $14)
    group by d.day
)
select day, runs, failures, errors from selected order by day
