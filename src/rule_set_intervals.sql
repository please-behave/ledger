-- Requires the CTEs of `policy_timeline.sql` and `policy_outcome.sql` for the repositories whose
-- forecasts were just deleted. The Rule Sets of a repository are those evaluated at one of its
-- dates and those whose interval that has begun does not end their requirement. Each has an
-- outcome at every date of its repository, `not_required` where no stage in force requires it, and
-- a row is appended where it differs from the one before: from the interval that has begun for
-- today, which starts now, and from the date before for each later date, which is a forecast.
begun as (
    select distinct on (i.repository, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
                        coalesce(i.rule_set_id, ''))
           i.repository, i.rule_set_source, i.rule_set_path, i.rule_set_id, i.outcome
    from repository_state_intervals as i
    where i.repository in (select repository from repositories)
      and i.dimension = 'rule_set'
      and i.valid_from <= now()
    order by i.repository, coalesce(i.rule_set_source, ''), coalesce(i.rule_set_path, ''),
             coalesce(i.rule_set_id, ''), i.valid_from desc, i.id desc
), tracked as (
    select repository, rule_set_source, rule_set_path, rule_set_id from evaluated
    union
    select repository, rule_set_source, rule_set_path, rule_set_id from begun
    where outcome <> 'not_required'
), compared as (
    select t.repository, t.rule_set_source, t.rule_set_path, t.rule_set_id, a.applies_from,
           coalesce(e.outcome, 'not_required') as outcome,
           coalesce(
               lag(coalesce(e.outcome, 'not_required')) over (
                   partition by t.repository, t.rule_set_source, t.rule_set_path, t.rule_set_id
                   order by a.applies_from),
               b.outcome, 'not_required') as previous_outcome
    from tracked as t
    join applying as a on a.repository = t.repository
    left join evaluated as e
      on (e.repository, e.applies_from, e.rule_set_source, e.rule_set_path, e.rule_set_id)
         = (t.repository, a.applies_from, t.rule_set_source, t.rule_set_path, t.rule_set_id)
    left join begun as b
      on (b.repository, b.rule_set_source, b.rule_set_path, b.rule_set_id)
         = (t.repository, t.rule_set_source, t.rule_set_path, t.rule_set_id)
)
insert into repository_state_intervals
    (repository, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, valid_from, forecast)
select repository, 'rule_set', rule_set_source, rule_set_path, rule_set_id, outcome,
       case when applies_from > (select day from today)
            then (applies_from - interval '1 microsecond')::timestamptz + interval '1 microsecond'
            else now() end,
       applies_from > (select day from today)
from compared
where outcome <> previous_outcome
order by repository, rule_set_source, rule_set_path, rule_set_id, applies_from
