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
violation that is still open. `outcome` is the outcome of the interval.
`next_outcome` is the outcome of the interval that ends this one, and `null`
exactly when `end` is `null`. `history_start` is `true` when the interval began
with the history of its repository, so that the violation may have begun
before. Only intervals that have begun count; a forecast that has not begun
ends nothing.

The optional parameter `outcomes` is `failing`, the default, or `all`. With
`all`, `violations` holds the intervals of every outcome that intersect the
period, under the same rules for `start`, `end`, `history_start`, order and
intervals that have begun, except those with the outcome `not_required`.
`outcome` is then one of `no_evidence`, `missing`, `outdated`, `failing`,
`waived` or `met`, with the meaning of the
[outcomes of the repository policy](repository-policy.md#outcomes), and without
the parameter it is always `failing`. `next_outcome` also may be
`not_required`, the state once no stage in force requires the Rule Set: an
`end` followed by `not_required` means that the Rule Set stopped being
required, not that it was met. `all` is accepted only with the repository
scope; with another scope, another value or a repeated parameter the report
returns `400`. The fields `outcome` and `next_outcome` and the parameter are
optional, so adding them keeps the compatibility version.

The read changes no stored data.
