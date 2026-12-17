-- Requires the CTEs of `report_scope.sql`. Each rule version and execution point that ran in the
-- repositories in scope within the period with its runs, failures (FAIL or ERROR results) and the
-- last day with a failure, ranked by failures and then runs within those that failed and those
-- that never failed, with the number of each. Only the first `$9` of each rank are returned.
ran as (
    select d.rule_source, d.rule_path, d.rule_local_id, d.rule_version, d.execution_point,
           sum(d.runs)::bigint as runs, sum(d.fail_count + d.error_count)::bigint as failures,
           max(d.day) filter (where d.fail_count + d.error_count > 0) as last_failure
    from rule_result_days as d
    where d.repository in (select repository from scoped)
      and d.day between $7 and $8
    group by 1, 2, 3, 4, 5
    having sum(d.runs) > 0
), ranked as (
    select ran.*, failures > 0 as failed,
           count(*) over (partition by failures > 0) as total,
           row_number() over (
               partition by failures > 0
               order by failures desc, runs desc, rule_source collate "C", rule_path collate "C",
                        rule_local_id collate "C", rule_version collate "C",
                        execution_point collate "C") as rank
    from ran
)
select rule_source, rule_path, rule_local_id, rule_version, execution_point, runs, failures,
       last_failure, failed, total
from ranked
where rank <= $9
order by failed desc, rank
