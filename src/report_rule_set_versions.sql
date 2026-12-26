-- Requires the CTE `visible`. The versions of the Rule Set $3, $4, $5 that a visible repository used
-- in the period $6 to $7, without the deleted repositories and those archived today unless $8, by numeric version, so that A.B and A.B.0 are one version, with the
-- spelling seen first, the first and last day on which a visible repository used it, and per
-- day of the period the number of visible repositories that used it. A repository used a version
-- on every day from the day it was first seen with it to the day it was last seen with it, as
-- `rule_set_versions_seen` keeps only these two times. The days are counted as changes at the
-- first day and after the last day, summed in date order, instead of one row per repository and
-- day.
seen as materialized (
    select repository_id,
           array[split_part(version, '.', 1)::numeric, split_part(version, '.', 2)::numeric,
                 coalesce(nullif(split_part(version, '.', 3), '')::numeric, 0)] as version_key,
           version, first_seen_at, last_seen_at
    from rule_set_versions_seen
    where (rule_set_source, rule_set_path, rule_set_id) = ($3, $4, $5)
      and repository_id in (select repository_id from visible)
      and ($8::boolean or repository_id not in (
          select repository_id from repository_inventory where archived))
      and repository_id not in (select repository_id from repository_inventory where gone_at is not null)
), used as (
    select repository_id, version_key,
           min(first_seen_at)::date as first_day,
           max(last_seen_at)::date as last_day
    from seen
    group by repository_id, version_key
), versions as (
    select u.version_key,
           (select s.version from seen as s where s.version_key = u.version_key
            order by s.first_seen_at, s.version limit 1) as version,
           min(u.first_day) as first_day, max(u.last_day) as last_day
    from used as u
    group by u.version_key
    having min(u.first_day) <= $7::date and max(u.last_day) >= $6::date
), changes as (
    select version_key, greatest(first_day, $6::date) as day, count(*) as change
    from used
    where first_day <= $7::date and last_day >= $6::date
    group by 1, 2
    union all
    select version_key, last_day + 1, -count(*)
    from used
    where last_day >= $6::date and last_day < $7::date
    group by 1, 2
), days as (
    select v.version_key, d.day::date as day,
           coalesce(sum(c.change) over (partition by v.version_key order by d.day), 0)::bigint
               as repositories
    from versions as v
    cross join generate_series($6::date::timestamp, $7::date::timestamp, interval '1 day') as d(day)
    left join (
        select version_key, day, sum(change) as change from changes group by 1, 2
    ) as c on (c.version_key, c.day) = (v.version_key, d.day::date)
)
select coalesce(jsonb_agg(jsonb_build_object(
           'version', v.version,
           'first_seen', v.first_day::text,
           'last_seen', v.last_day::text,
           'days', (
               select jsonb_agg(jsonb_build_object('date', d.day::text,
                                                   'repositories', d.repositories)
                                order by d.day)
               from days as d
               where d.version_key = v.version_key))
           order by v.version_key), '[]'::jsonb)
from versions as v
