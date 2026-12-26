-- Requires the CTEs of `report_scope.sql`. The runs, those not run and the failures per day of the period of one rule
-- version ($17 to $20) at one execution point ($21) over the repositories in scope, with the errors
-- among the failures.
selected as (
    select d.day, sum(d.runs)::bigint as runs, sum(d.not_run_count)::bigint as not_run,
           sum(d.fail_count + d.error_count)::bigint as failures,
           sum(d.error_count)::bigint as errors
    from rule_result_days as d
    where d.repository_id in (select repository_id from scoped)
      and d.day between $7 and $8
      and (d.rule_source, d.rule_path, d.rule_local_id, d.rule_version, d.execution_point)
          = ($17, $18, $19, $20, $21)
    group by d.day
)
select day, runs, not_run, failures, errors from selected order by day
