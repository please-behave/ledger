# Violation duration report

`GET /v1/reports/violations` lists, for the visible repositories of a scope,
the intervals in which a required Rule Set was `failing` (why:DEC-0048). It
takes the scope and the period of the
[compliance over time report](compliance-report.md#scope-and-period), which
also defines `repositories`, the visibility and the errors. The
[response schema](violation-report.schema.json) defines the shape and
[api.yaml](api.yaml) the compatibility version.

The report reads the state intervals; `recorded_since` is the day of the
earliest one that has begun
([recorded since](compliance-report.md#recorded-since)).

`violations` holds each failing interval of a counted Rule Set of a repository
in scope that intersects the period, newest first, with the `repository`, the
Rule Set `set` and the time it began, `start`. `end` is the time the next
interval of the Rule Set began, which may lie after the period, or `null` for a
violation that is still open. `history_start` is `true` when the interval began
with the history of its repository, so that the violation may have begun
before. Only intervals that have begun count.

The read changes no stored data.
