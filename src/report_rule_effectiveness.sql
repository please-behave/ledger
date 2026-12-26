-- Requires the CTEs of `report_scope.sql`. Each rule version and execution point that ran in the
-- repositories in scope within the period with its runs, those of them not run, failures (FAIL or ERROR results), errors
-- (ERROR results) and the last day with a failure, ranked within those that failed and those that
-- never failed, with the number of each, and only the first `$17` of each rank are returned. `$18`
-- ranks by errors instead of failures and then lists as failed only those with an error; those
-- with failures but no error are left out then.
ran as (
    select d.rule_source, d.rule_path, d.rule_local_id, d.rule_version, d.execution_point,
           sum(d.runs)::bigint as runs, sum(d.not_run_count)::bigint as not_run,
           sum(d.fail_count + d.error_count)::bigint as failures,
           sum(d.error_count)::bigint as errors,
           max(d.day) filter (where d.fail_count + d.error_count > 0) as last_failure
    from rule_result_days as d
    where d.repository_id in (select repository_id from scoped)
      and d.day between $7 and $8
    group by 1, 2, 3, 4, 5
    having sum(d.runs) > 0
), classed as (
    select ran.*,
           case when failures = 0 then 'never_failed'
                when not $18::boolean or errors > 0 then 'failed'
           end as class
    from ran
), ranked as (
    select classed.*, class = 'failed' as failed,
           count(*) over (partition by class) as total,
           row_number() over (
               partition by class
               order by case when $18::boolean then errors else 0 end desc, failures desc, runs desc,
                        rule_source collate "C", rule_path collate "C",
                        rule_local_id collate "C", rule_version collate "C",
                        execution_point collate "C") as rank
    from classed
    where class is not null
)
select rule_source, rule_path, rule_local_id, rule_version, execution_point, runs, not_run, failures, errors,
       last_failure, failed, total
from ranked
where rank <= $17
order by failed desc, rank
