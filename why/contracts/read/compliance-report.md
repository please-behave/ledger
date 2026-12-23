# Compliance over time report

`GET /v1/reports/compliance` counts, for each day of a period, the visible
repositories of a scope by status and their required Rule Sets by outcome
(why:DEC-0067). The [response schema](compliance-report.schema.json) defines the
shape and [api.yaml](api.yaml) the compatibility version. The reports read the
history of status and policy outcomes (REQ-0121, REQ-0122) and the
[monitoring history](monitoring-history.md); they change no stored data.

## Scope and period

The report reads of the ledger, this one, the
[violation duration](violation-report.md), the [exemptions](exemption-report.md),
the [point in time](point-in-time-report.md), the
[rule effectiveness](rule-effectiveness-report.md), the
[hook friction](hook-friction-report.md), the
[hook coverage](hook-coverage-report.md), the
[releases of a scope](releases-report.md), the
[state changes](state-changes-report.md) and the
[Rule Set versions in use](rule-set-versions-report.md), share these rules. Every
query parameter appears at most once; a missing, repeated, unknown or invalid
one returns `400`.

Except for the point in time, a report names its repositories in one of two
ways. The first is a single object, one of these groups alone, with no other
scope parameter:

| Scope | Parameters | Repositories in scope |
| --- | --- | --- |
| Repository | `repository`, compared ignoring case, not empty and without a NUL character | That repository. |
| Policy | `policy_source`, `policy_path`, `policy_ref`, as in a [policy registration](../ingest/policy-registration.md) | The repositories of each owner whose binding of the policy was in force on a day of the period. Only the Rule Sets that a registered state of the policy assigns count. |
| Rule Set | `rule_set_source`, `rule_set_path`, `rule_set_id`, as for [registered rules](rule.md) | The repositories of which the Rule Set was required at some time up to the end of the period. Only that Rule Set counts. |

The second is an attribute selection: one or more of these filters, combined
with AND, over the repositories the viewer can see:

| Filter | Parameters | Values | Repositories |
| --- | --- | --- | --- |
| All | `all` | exactly `true` | Every visible repository. Only alone. |
| Organization | `platform`, `host`, `owner`, all three | as on [binding writes](../ingest/policy-bindings.md) | The repositories of the owner. |
| Mine | `mine` | exactly `true` | The repositories whose fresh stored access lists the viewer with the permission `push`, `maintain` or `admin`, the rule of `viewer_permission` on the [repository overview](repository-overview.md). A repository marked gone is not the viewer's. |
| Class | `class_source`, `class_path`, `class_ref`, `class_id`, all four | `class_source`, `class_path` and `class_ref` as in a [policy registration](../ingest/policy-registration.md); `class_id` as a class ID of the policy document, 1 to 128 characters of `A-Z`, `a-z`, `0-9`, `_` and `-` | The members of the class as the [repository policy read](repository-policy.md) decides them, in the repositories of every owner that binds the policy now, in the current state of the policy. An `all` or attribute class leaves out forks, a list class includes them; archived repositories belong to no class, and repositories with unknown property values match no attribute class. A class the current state does not declare, or a policy no owner binds, selects nothing. |
| Custom property | `property`, `value`, both | each 1 to 75 characters without a NUL character, the bounds of a property name and text in a [platform sync](../ingest/platform-sync.md) | The repositories whose stored property values are known and whose property `property` is `value` or, for a list of values, contains it, compared exactly, as for attribute classes. Forks are included, archived repositories as every scope includes them ([archived repositories](#archived-and-gone-repositories)); repositories with unknown values match nothing. |

So the organization filter alone selects the repositories of one owner,
`mine=true` alone the viewer's repositories of every owner, and both together
the viewer's repositories of one owner. A selection counts every Rule Set
required of its repositories; only the policy and Rule Set scopes restrict the
counted Rule Sets.

A selection follows today's state: the viewer's visibility, the inventory, for
`mine` the stored access, for a class the bindings and the current policy
versions, and for a class or custom property the stored property values as
they are now; the property history is not consulted. A history for a selection counts
the repositories that belong to it today, also for past days.

Besides a missing, repeated, unknown or invalid parameter, these return `400`:
no scope parameter at all; a single-object group together with any other scope
parameter; `all` together with any other scope parameter; `all` or `mine` with
a value other than `true`; an organization filter without all three of its
parameters, a class filter without all four, and a property filter without
both; a class or property value outside its format; and a class or property
filter together with `all` or a single-object group.

The period runs from the day `from` to the day `to`, both included, as calendar
dates `YYYY-MM-DD` in the [time zone of the ledger](viewer-access.md#time-zone).
`to` is not before `from` and not after today, and the period has at most 400
days.

A report sums only over the repositories in scope that the viewer can see
([visibility](viewer-access.md#visibility)), and `repositories` states how many
these are. A scope of which the viewer sees nothing, including an unknown one,
returns `0` and empty results.

### Archived and gone repositories

Every report that selects repositories by a scope leaves out the repositories
that are archived today, as the [repository overview](repository-overview.md)
does, so that a count of a report and the overview's count for the same scope
agree; the last day of this report counts the states the overview's entries
show. The optional boolean parameter `include_archived` counts them: `true`
returns what the report returned before archived repositories were left out,
`false` is the default, and another value returns `400`. The point in time
report names one repository and takes no such parameter. As with visibility,
today's archive flag applies to every day of the period: a repository archived
today is left out also for the days before it was archived, and one archived
earlier and restored counts on every day. The kept end-of-day rows are kept per
repository, so a report read from them counts only the repositories the scope
selects with this rule. A class never selects an archived repository, also with
`include_archived=true`, as on the overview. The parameter is optional and the
shape of the responses stays, so it keeps the compatibility version.

A repository marked gone by a [platform sync](../ingest/platform-sync.md)
counts in a report as on the overview: while the viewer can still see it,
that is while stored access read no longer ago than the maximum age lists
them, it is in scope and counted like any other repository, and afterwards
it is not. It is never the viewer's own for `mine`, as `viewer_permission` on
the overview is `null` for it.

The history of a repository begins with its first recorded interval; it is
never reconstructed. Times before it are reported as without history.

### Recorded since

Each report states in the optional field `recorded_since` the first day
recorded for the history it reads, as a calendar date, or `null` when
nothing is recorded for the repositories it counts. It is the day of the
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

For a scope that is a set of repositories (all, organization, `mine`, class,
custom property and repository), the ledger counts the days up to its last
closed day from the end-of-day state it keeps of each repository, and each
later day from that state and the intervals begun since, once the kept state
covers the whole history; until then, and for policy and Rule Set scopes, it
counts from the intervals. Both give the same counts.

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
  no longer required counts nowhere. For a scope that is a set of
  repositories, no Rule Set of a repository whose monitoring was `ignored` at
  the end of the day counts, with any outcome, `met`, `waived` and
  `no_evidence` included (why:DEC-0064), so that the outcomes sum to what was
  required of the repositories that count; on the other days its Rule Sets
  count, and `lenient` changes nothing here. `monitoring`, `states` (as
  `exempt`), `statuses`, `verdicts`, `without_history` and `repositories`
  still count the repository. Policy and Rule Set scopes count the Rule Sets
  of their repositories whatever the monitoring mode. The rule is applied when
  the report is read, so closed days follow it without a rewritten row; the
  shape stays and so does the compatibility version. What an exemption covers
  stays in the [exemptions report](exemption-report.md), the
  [violation duration report](violation-report.md), the
  [point in time report](point-in-time-report.md), the
  [repository policy read](repository-policy.md), the policy summary of the
  [repository overview](repository-overview.md) and the
  [policy compliance summary](policy-summary.md), which do not apply this rule,
  and the [state changes](state-changes-report.md) report states, not
  outcomes.
- `monitoring`: the repositories whose monitoring mode was `lenient` or
  `ignored`.
- `states`: for a scope that is a set of repositories, the repositories with
  history by their state at the end of the day under REQ-0144: `in_order`,
  `to_fix`, `not_checked` and `exempt`. The four sum to the repositories with
  history; those without history count in no state. `exempt` counts exactly
  the repositories whose monitoring was `ignored` at the end of the day. A
  leniently monitored repository counts in the state it would have without the
  mode, except that an overdue head makes it `in_order` (why:DEC-0064);
  `monitoring` still counts `lenient` and `ignored` apart. Earlier releases
  counted a leniently monitored repository with an overdue head as `exempt`;
  the mapping changed without a change of the shape, so it keeps the
  compatibility version, and closed days read with the new mapping because
  the state is never stored. The state is derived when
  the report is read and never stored. `states` is absent for policy and
  Rule Set scopes, where only some Rule Sets count. The field is optional in
  the schema, so adding it keeps the compatibility version.

| Status | Meaning |
| --- | --- |
| `200` | The report. |
| `400` | The scope or the period is missing or invalid, or a parameter is repeated or unknown. |
