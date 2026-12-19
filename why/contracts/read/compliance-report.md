# Compliance over time report

`GET /v1/reports/compliance` counts, for each day of a period, the visible
repositories of a scope by status and their required Rule Sets by outcome
(why:DEC-0048). The [response schema](compliance-report.schema.json) defines the
shape and [api.yaml](api.yaml) the compatibility version. The reports read the
history of status and policy outcomes (REQ-0121, REQ-0122) and the
[monitoring history](monitoring-history.md); they change no stored data.

## Scope and period

The report reads of the ledger, this one, the
[violation duration](violation-report.md), the [exemptions](exemption-report.md),
the [point in time](point-in-time-report.md), the
[rule effectiveness](rule-effectiveness-report.md), the
[hook friction](hook-friction-report.md) and the
[hook coverage](hook-coverage-report.md), share these rules. Every
query parameter appears at most once; a missing, repeated, unknown or invalid
one returns `400`.

Except for the point in time, a report names its repositories in one of two
ways. The first is a single object, one of these groups alone, with no other
scope parameter:

| Scope | Parameters | Repositories in scope |
| --- | --- | --- |
| Repository | `repository`, compared ignoring case, not empty and without a NUL character | That repository. |
| Policy | `policy_source`, `policy_path`, `policy_ref`, as in a [policy registration](../ingest/policy-registration.md) | The repositories of each owner whose binding of the policy was in force on a day of the period. Only the Rule Sets that a registered version of the policy assigns count. |
| Rule Set | `rule_set_source`, `rule_set_path`, `rule_set_id`, as for [registered rules](rule.md) | The repositories of which the Rule Set was required at some time up to the end of the period. Only that Rule Set counts. |

The second is an attribute selection: one or more of these filters, combined
with AND, over the repositories the viewer can see:

| Filter | Parameters | Values | Repositories |
| --- | --- | --- | --- |
| All | `all` | exactly `true` | Every visible repository. Only alone. |
| Organization | `platform`, `host`, `owner`, all three | as on [binding writes](../ingest/policy-bindings.md) | The repositories of the owner. |
| Mine | `mine` | exactly `true` | The repositories whose fresh stored access lists the viewer with the permission `push`, `maintain` or `admin`, the rule of `viewer_permission` on the [repository overview](repository-overview.md). A repository marked gone is not the viewer's. |
| Class | reserved | | |
| Custom property | reserved | | |

So the organization filter alone selects the repositories of one owner,
`mine=true` alone the viewer's repositories of every owner, and both together
the viewer's repositories of one owner. A selection counts every Rule Set
required of its repositories; only the policy and Rule Set scopes restrict the
counted Rule Sets.

A selection follows today's state: the viewer's visibility, the inventory and,
for `mine`, the stored access as they are now. A history for a selection counts
the repositories that belong to it today, also for past days.

Besides a missing, repeated, unknown or invalid parameter, these return `400`:
no scope parameter at all; a single-object group together with any other scope
parameter; `all` together with any other scope parameter; `all` or `mine` with
a value other than `true`; and an organization filter without all three of its
parameters.

The period runs from the day `from` to the day `to`, both included, as calendar
dates `YYYY-MM-DD` in UTC (why:DEC-0027). `to` is not before `from` and not
after today, and the period has at most 400 days.

A report sums only over the repositories in scope that the viewer can see
([visibility](viewer-access.md#visibility)), and `repositories` states how many
these are. A scope of which the viewer sees nothing, including an unknown one,
returns `0` and empty results.

The history of a repository begins with its first recorded interval; it is
never reconstructed. Times before it are reported as without history.

### Recorded since

Each report states in the optional field `recorded_since` the first day
recorded for the history it reads, as a calendar date in UTC, or `null` when
nothing is recorded for the repositories it counts. It is the UTC day of the
earliest record over the visible repositories in scope, and it does not depend
on the period except through the repositories in scope, which for a policy or
Rule Set scope depend on it. It may lie before, inside or after the period.
The histories begin on different days:

| Report | History | `recorded_since` |
| --- | --- | --- |
| Compliance, violations, exemptions | The state intervals (REQ-0121), never reconstructed. | The earliest interval that has begun, of any dimension: the start of a repository's history. |
| Rule effectiveness | The rule result aggregates (REQ-0125), backfilled from every stored result (REQ-0126). | The earliest first run of a rule. |
| Hook friction | The commit summaries (REQ-0128), backfilled from stored push records and check attestations. | The earliest first push of a commit. |
| Hook coverage | The commit summaries. | The earliest first check of a commit. |

While a backfill is in progress, the date of a report that reads aggregates can
move earlier until it completes. The compliance report also states the field
for each entry of `owners`, over that owner's repositories in scope. The field
is optional in the schema, so adding it keeps the compatibility version.

## Days

The state of a day is the one at its end, for today the one now: the newest
recorded interval that has begun by then. A forecast whose time has come counts
as history; one that has not is ignored. A state that held only within a day
counts on no day.

`days` holds one entry per day of the period in order, with the sums over the
scope, and `owners` the same per owner of a repository in scope, ordered by
platform, host and owner, with the owner's `repositories`. Each day counts:

- `without_history`: repositories without a recorded status by the end of the
  day. They count nowhere else.
- `statuses`: the other repositories by the state of the status ladder
  (REQ-0060), and `verdicts` those whose status records the verdict of a check
  by that verdict (`pass`, `fail`, `error`).
- `outcomes`: the required Rule Sets of the repositories by the outcome of the
  [repository policy read](repository-policy.md#outcomes). A Rule Set that is
  no longer required counts nowhere.
- `monitoring`: the repositories whose monitoring mode was `lenient` or
  `ignored`.

| Status | Meaning |
| --- | --- |
| `200` | The report. |
| `400` | The scope or the period is missing or invalid, or a parameter is repeated or unknown. |
