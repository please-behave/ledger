-- The codes of the end-of-day rows of `repository_days`, the one place that maps them to the names
-- of the state intervals, the monitoring events and the report contracts.
state_codes (name, code) as (
    values ('never_integrated', 0::smallint), ('unknown', 1::smallint), ('current', 2::smallint),
           ('pending', 3::smallint), ('overdue', 4::smallint)
), verdict_codes (name, code) as (
    values ('PASS', 0::smallint), ('FAIL', 1::smallint), ('ERROR', 2::smallint)
), mode_codes (name, code) as (
    values ('lenient', 0::smallint), ('ignored', 1::smallint)
)
