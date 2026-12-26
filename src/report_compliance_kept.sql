-- Requires `repository_day_codes.sql`, and `report_compliance_counted.sql` follows. The kept
-- end-of-day state of the repositories $1 on each day from $3 to $4 up to the last closed day $5.
-- The repositories are passed as an array, so that the scan of the rows is planned without a
-- materialized scope and can run in parallel.
states as (
    select repository_id, day, state, verdict, monitoring, met, failing, outdated, missing,
           no_evidence, waived
    from repository_days
    where repository_id = any($1::bigint[]) and day between $3::date and least($4::date, $5::date)
)