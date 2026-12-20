# Hook friction report

`GET /v1/reports/hook-friction` states, for the visible repositories of a
scope, how often the local hooks ran before the commits pushed within a period
and which rules held them up (why:DEC-0048, why:DEC-0047). It takes the scope
and the period of the [compliance over time report](compliance-report.md#scope-and-period),
which also defines `repositories`, the visibility and the errors. The
[response schema](hook-friction-report.schema.json) defines the shape and
[api.yaml](api.yaml) the compatibility version.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

`recorded_since` is the day of the earliest first push of a commit in the
repositories in scope
([recorded since](compliance-report.md#recorded-since)).

The report reads the commit summaries (REQ-0128): a commit counts on the UTC
day on which the ledger received the first push record that contains it, when
that day lies in the period. Its runs are the attestations that resolve to it
through a link of a push record under the newest-link rule of the
[commit pushes read](commit-pushes.md), counted once for each distinct
execution point; a run not passed is one whose `overall` is not `PASS`.

`commits` counts the pushed commits of the period and `points` holds per
execution point, in code point order, the counts over them:

- `commits_with_runs`: the commits with at least one run at the point, and
  `commits_with_repeats` those with more than one.
- `runs` and `runs_not_passed`: their runs and runs not passed.
- `mean_runs`: the runs per commit with runs, and `repeat_share` the share of
  those commits with more than one run.

A pushed commit without runs at a point counts at no point; the
[hook coverage report](hook-coverage-report.md) covers missing local evidence.
`days` holds one entry per day of the period in order with the same counts of
the commits first pushed that day.

`rules` ranks the rule versions per execution point by `runs_not_passed`, the
`FAIL` or `ERROR` results of the rule in the runs not passed that resolve to a
pushed commit of the period, counted once for each commit and execution point,
then by the `commits` they held up, then by rule and execution point in code
point order. A rule is identified as in the
[rule effectiveness report](rule-effectiveness-report.md). It holds at most the
first 100 `entries` and states in `total` how many there are.

The read changes no stored data.
