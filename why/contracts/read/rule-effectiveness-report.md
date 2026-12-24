# Rule effectiveness report

`GET /v1/reports/rule-effectiveness` states, for the visible repositories of a
scope, how often each rule version ran and failed at each execution point
within a period, and whether it ever failed then (why:DEC-0067). It takes the
scope and the period of the
[compliance over time report](compliance-report.md#scope-and-period), which
also defines `repositories`, the visibility and the errors. The scope selects
the repositories; every rule that ran in them counts, also for a policy or Rule
Set scope. The [response schema](rule-effectiveness-report.schema.json)
defines the shape and [api.yaml](api.yaml) the compatibility version.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

The report reads the rule result aggregates (REQ-0125, REQ-0126) by the day
on which the ledger received each result. A rule is identified by its `rule`
`source`, `path`, `id` and `version` as the rule metadata of the result names
them, with an empty `version` when the metadata has none. A result without
rule metadata is listed under its result ID as `id` with an empty `source`,
`path` and `version`. A result counts once for each execution point of its
attestation; a failure is a `FAIL` or `ERROR` result.

`recorded_since` is the day of the earliest first run of a rule in the
repositories in scope
([recorded since](compliance-report.md#recorded-since)).

`failed` lists each rule version and execution point with at least one failure
within the period, with its `runs`, `failures`, `failure_rate` (failures per
run) and `last_failure`, the last day of the period with a failure. They are
ranked by failures, then by runs, then by rule and execution point in code
point order. `errors` is the number of those failures that are `ERROR`
results, from `0` to `failures`. `never_failed` lists those that ran within the period without a
failure, with their `runs`, ranked by runs and then the same way. Each holds at
most the first 100 `entries` and states in `total` how many there are.

`runs` counts every result, also those with the status `NOT_RUN`. `not_run`,
beside `runs` in both lists and in the series below, is the number of these,
from `0` to `runs`. The field is optional in the schema, so adding it keeps the
compatibility version.

## Ranking by errors

The optional parameter `rank` is `failures`, the default, or `errors`. With
`errors`, `failed` lists only the rule versions and execution points with at
least one error within the period, ranked by errors, then failures, then runs,
then by rule and execution point in code point order, and `total` counts those
entries. `never_failed` and `series` do not change. Any other value or a
repeated parameter returns `400`, as the shared rules of
[scope and period](compliance-report.md#scope-and-period) require. The fields
`errors` and `rank` are optional, so adding them keeps the compatibility
version.

## Series of one rule

The optional parameters `rule_source`, `rule_path`, `rule_id`, `rule_version`
and `execution_point` select one rule version at one execution point; they are
given all five or none. `rule_source`, `rule_path` and `rule_version` are empty
for a result without rule metadata; otherwise `rule_source`, `rule_path` and
`rule_id` follow [registered rules](rule.md) and `rule_version` is empty or a
version of the [attestation envelope](../ingest/attestation.md). `rule_id` and
`execution_point` are not empty and contain no NUL character. Other values
return `400`.

`series` then holds the selected rule and, in `days`, one entry per day of the
period in order with its `runs`, `failures` and `errors`, `0` on a day without runs. It
is `null` without a selection.

The read changes no stored data.
