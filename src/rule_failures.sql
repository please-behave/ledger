-- Requires the CTEs of `report_scope.sql` for the scope of every visible repository. The
-- repositories in scope in which the rule $17 to $19, of the version $20 and at the execution
-- point $21 when given, failed within the period, with its runs, failures (FAIL or ERROR results)
-- and errors (ERROR results) there, the receipt time of the newest failure and the newest
-- attestation with a FAIL result of the rule, or the newest with an ERROR result when there is no
-- FAIL. The runs are counted by the days kept at ingest: a failure of a day kept in another time
-- zone than the present one can lie up to 26 hours outside the period, and is looked up there only
-- when the period holds none. The first `$22` by failures, then the last failure, both descending, with the number of
-- repositories in which the rule failed and in which it ran at all, also without any. Only the
-- candidates that the days of their failures can still rank among the first `$22` read
-- attestations.
ran as (
    select d.repository_id, sum(d.runs)::bigint as runs,
           sum(d.fail_count + d.error_count)::bigint as failures,
           sum(d.error_count)::bigint as errors,
           max(d.day) filter (where d.fail_count + d.error_count > 0) as last_day
    from rule_result_days as d
    where d.repository_id in (select repository_id from scoped)
      and d.day between $7 and $8
      and (d.rule_source, d.rule_path, d.rule_local_id) = ($17, $18, $19)
      and ($20::text is null or d.rule_version = $20)
      and ($21::text is null or d.execution_point = $21)
    group by d.repository_id
    having sum(d.runs) > 0
), failed as (
    select ran.*, rank() over (order by failures desc, last_day desc) as candidate
    from ran
    where failures > 0
), found as (
    select f.*,
           coalesce(newest_fail.id, case when nearby.status = 'FAIL' then nearby.id end)
               as failed_attestation,
           coalesce(newest_error.id, case when nearby.status = 'ERROR' then nearby.id end)
               as errored_attestation,
           coalesce(greatest(newest_fail.received_at, newest_error.received_at),
                    nearby.received_at) as last_failure_at
    from failed as f
    left join lateral (
        select a.id, a.received_at
        from attestations as a
        join attestation_results as r on r.attestation_id = a.id
        where a.repository_id = f.repository_id
          and a.received_at >= (select starts from period)
          and a.received_at < (select ends from period)
          and ($21::text is null or $21 = any(a.execution_points))
          and coalesce(r.rule_source, '') = $17 and coalesce(r.rule_path, '') = $18
          and coalesce(r.rule_local_id, r.rule_id) = $19
          and ($20::text is null or coalesce(r.rule_version, '') = $20)
          and r.status = 'FAIL'
        order by a.received_at desc, a.id desc
        limit 1
    ) as newest_fail on true
    left join lateral (
        select a.id, a.received_at
        from attestations as a
        join attestation_results as r on r.attestation_id = a.id
        where a.repository_id = f.repository_id
          and a.received_at >= (select starts from period)
          and a.received_at < (select ends from period)
          and ($21::text is null or $21 = any(a.execution_points))
          and coalesce(r.rule_source, '') = $17 and coalesce(r.rule_path, '') = $18
          and coalesce(r.rule_local_id, r.rule_id) = $19
          and ($20::text is null or coalesce(r.rule_version, '') = $20)
          and r.status = 'ERROR'
        order by a.received_at desc, a.id desc
        limit 1
    ) as newest_error on true
    left join lateral (
        select a.id, a.received_at, r.status
        from attestations as a
        join attestation_results as r on r.attestation_id = a.id
        where newest_fail.id is null and newest_error.id is null
          and a.repository_id = f.repository_id
          and a.received_at >= (select starts from period) - interval '26 hours'
          and a.received_at < (select ends from period) + interval '26 hours'
          and ($21::text is null or $21 = any(a.execution_points))
          and coalesce(r.rule_source, '') = $17 and coalesce(r.rule_path, '') = $18
          and coalesce(r.rule_local_id, r.rule_id) = $19
          and ($20::text is null or coalesce(r.rule_version, '') = $20)
          and r.status in ('FAIL', 'ERROR')
        order by a.received_at desc, a.id desc, r.status desc
        limit 1
    ) as nearby on true
    where f.candidate <= $22
), counted as (
    select count(*) filter (where failures > 0) as total, count(*) as ran from ran
)
select listed.*, counted.total, counted.ran
from counted
left join lateral (
    select scoped.repository, runs, failures, errors,
           to_char(last_failure_at at time zone 'utc',
                   'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') as last_failure_at,
           failed_attestation::text,
           case when failed_attestation is null then errored_attestation end::text
               as errored_attestation
    from found join scoped using (repository_id)
    order by failures desc, found.last_failure_at desc nulls last, scoped.repository collate "C"
    limit $22
) as listed on true
