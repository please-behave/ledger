-- Requires the CTEs of `report_scope.sql` for the scope of every visible repository. The
-- repositories in scope in which the rule $16 to $18, of the version $19 and at the execution
-- point $20 when given, failed within the period, with its runs, failures (FAIL or ERROR results)
-- and errors (ERROR results) there, the receipt time of the newest failure and the newest
-- attestation with a FAIL result of the rule, or the newest with an ERROR result when there is no
-- FAIL. The first `$21` by failures, then the last failure, both descending, with the number of
-- repositories in which the rule failed and in which it ran at all, also without any. Only the
-- candidates that the days of their failures can still rank among the first `$21` read
-- attestations.
ran as (
    select d.repository, sum(d.runs)::bigint as runs,
           sum(d.fail_count + d.error_count)::bigint as failures,
           sum(d.error_count)::bigint as errors,
           max(d.day) filter (where d.fail_count + d.error_count > 0) as last_day
    from rule_result_days as d
    where d.repository in (select repository from scoped)
      and d.day between $7 and $8
      and (d.rule_source, d.rule_path, d.rule_local_id) = ($16, $17, $18)
      and ($19::text is null or d.rule_version = $19)
      and ($20::text is null or d.execution_point = $20)
    group by d.repository
    having sum(d.runs) > 0
), failed as (
    select ran.*, rank() over (order by failures desc, last_day desc) as candidate
    from ran
    where failures > 0
), found as (
    select f.*, newest_fail.id as failed_attestation, newest_fail.received_at as failed_at,
           newest_error.id as errored_attestation, newest_error.received_at as errored_at
    from failed as f
    left join lateral (
        select a.id, a.received_at
        from attestations as a
        join attestation_results as r on r.attestation_id = a.id
        where a.repository = f.repository
          and a.received_at >= (select starts from period)
          and a.received_at < (select ends from period)
          and ($20::text is null or $20 = any(a.execution_points))
          and coalesce(r.rule_source, '') = $16 and coalesce(r.rule_path, '') = $17
          and coalesce(r.rule_local_id, r.rule_id) = $18
          and ($19::text is null or coalesce(r.rule_version, '') = $19)
          and r.status = 'FAIL'
        order by a.received_at desc, a.id desc
        limit 1
    ) as newest_fail on true
    left join lateral (
        select a.id, a.received_at
        from attestations as a
        join attestation_results as r on r.attestation_id = a.id
        where a.repository = f.repository
          and a.received_at >= (select starts from period)
          and a.received_at < (select ends from period)
          and ($20::text is null or $20 = any(a.execution_points))
          and coalesce(r.rule_source, '') = $16 and coalesce(r.rule_path, '') = $17
          and coalesce(r.rule_local_id, r.rule_id) = $18
          and ($19::text is null or coalesce(r.rule_version, '') = $19)
          and r.status = 'ERROR'
        order by a.received_at desc, a.id desc
        limit 1
    ) as newest_error on true
    where f.candidate <= $21
), counted as (
    select count(*) filter (where failures > 0) as total, count(*) as ran from ran
)
select listed.*, counted.total, counted.ran
from counted
left join lateral (
    select repository, runs, failures, errors,
           to_char(greatest(failed_at, errored_at) at time zone 'utc',
                   'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as last_failure_at,
           failed_attestation::text,
           case when failed_attestation is null then errored_attestation end::text
               as errored_attestation
    from found
    order by failures desc, greatest(failed_at, errored_at) desc nulls last, repository collate "C"
    limit $21
) as listed on true
