# Repository overview

`GET /v1/repositories/overview` returns `200` with a heartbeat summary
and all repository entries from one read. The compatibility version
is in [api.yaml](api.yaml) and the
[response schema](repository-overview.schema.json) defines the shape.
Entries are ordered by ascending repository identity, then platform.

Each non-archived inventory row the viewer can see contributes an entry with
its current name as `repository` (`host/owner/name`), `platform` and
`managed: true`. A renamed repository contributes one entry, with everything
recorded under its former names (why:DEC-0080). An archived inventory row contributes an entry only when
the optional boolean query parameter `include_archived` is `true`. It defaults
to `false`. A malformed value returns `400`. Each entry includes `archived`,
which is `true` for archived inventory rows and `false` for all other entries
(why:DEC-0063).

A repository marked gone by a [platform sync](../ingest/platform-sync.md) is
deleted (why:DEC-0080). It contributes an entry only when the optional boolean
query parameter `include_deleted` is `true`, to viewers who can see it, and an
archived one only together with `include_archived=true`. The default is `false`
and a malformed value returns `400`. Such an entry carries `deleted_at`, the
completion time of the sync that no longer found the repository; every other
entry omits the field. The other fields hold what was last recorded, which
describes no current state. The parameter and the field are optional, so adding
them keeps the compatibility version.

Repositories are told apart by an internal identity (why:DEC-0081). A deleted
repository keeps its name in the entries when another repository took it. The
entry of such a deleted repository, and only that one, carries `repository_id`,
the identity as an opaque string, because its `repository` leads to the other
one. The field is optional, so adding it keeps the compatibility version.

A repository that no platform sync has registered is unverified: records name
it, but no collector confirms that it exists. It contributes an entry only when
the optional boolean query parameter `include_unverified` is `true`, only to
[viewers who administer the owner its name states](viewer-access.md#unverified-repositories)
and only in a read without a class, property or policy assignment filter. The
default is `false` and a malformed value returns `400`. Such an entry carries
`unverified: true`, `managed: false` and `platform: null`; every other entry
omits `unverified`. Its `state` is `unknown`, and it does not affect the
heartbeat summary. The parameter and the field are optional, so adding them
keeps the compatibility version.

Only [visible repositories](viewer-access.md#visibility) contribute entries by
default.
The heartbeat summary and every count a consumer derives from the entries
cover only them. A viewer who sees no repository receives an empty list.

## Monitoring

Every entry includes the current `monitoring` mode (why:DEC-0064). Like the entry, it is visible only to a viewer who can see the repository (why:DEC-0069).
`monitoring_note` explains the exception. `monitoring_set_by` identifies
the actor by immutable provider ID, and `monitoring_set_by_name` gives
their display name. `monitoring_set_at` gives the time the setting changed.
All four metadata fields are `null` for `full`. Monitoring leaves
overview membership and the status ladder unchanged. The cockpit changes
the setting through the [internal write contract](../ingest/repository-monitoring.md).

`viewer_administers` is `true` when stored access of that repository, read no
longer ago than the maximum age (`LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS`, see
the [viewer access contract](viewer-access.md)), lists the viewer as an
administrator, the rule that admits a monitoring write (why:DEC-0069). It is
`false` otherwise. Access to another repository, including as administrator
of a public one, does not count.

`viewer_permission` is the permission level the same stored access lists for
the viewer, one of `pull`, `triage`, `push`, `maintain` and `admin`, the
highest level the platform reports for them, team access included
(why:DEC-0069). It is `null` when no stored access of that repository lists
the viewer, when that access is older than the maximum age, and for a
repository marked gone, which also makes `viewer_administers` `false`. It is
`admin` exactly when `viewer_administers` is `true`. Access to another
repository of the owner, which makes a public repository visible, does not
count. The field is optional in the schema, so adding it keeps the
compatibility version.

## Conditions

`conditions` is the state that the repository has today under each monitoring
mode (why:DEC-0083): an object with the keys `full`, `lenient` and `ignored`.
The current state is the one under the entry's `monitoring`; the others state
what another mode would give (why:DEC-0064). Each has `state` (`in_order`,
`to_fix`, `not_checked` or `exempt`, the names of the
[compliance report](compliance-report.md)), `reason` (`null` for `in_order`)
and `since`, a time or `null`. The first matching row applies.

| Condition | `state` | `reason` | `since` |
| --- | --- | --- | --- |
| The mode is `ignored` | `exempt` | `ignored` | `null` |
| `policy.reasons` has a Rule Set that is `missing`, `outdated` or `failing` | `to_fix` | `requirement` | `policy.unmet_since` |
| `latest_check.overall` is `FAIL` | `to_fix` | `ci_failed` | `since` of the entry |
| `latest_check.overall` is `ERROR` | `to_fix` | `ci_error` | `since` of the entry |
| `state` is `never_integrated` | `not_checked` | `never` | `since` of the entry |
| `state` is `unknown` without a `head` | `not_checked` | `no_commit` | `since` of the entry |
| `state` is `unknown` with a `head` | `not_checked` | `not_synced` | `since` of the entry |
| `state` is `overdue` and the mode is `full` | `not_checked` | `unchecked` | `since` of the entry |
| Any other | `in_order` | `null` | `null` |

An archived, deleted or unverified entry omits the field, because it takes part
in no state. The field is derived on read and never stored. It is optional in
the schema, so adding it keeps the compatibility version.

## Ownership file

`ownership_file` is the repository-relative path of the CODEOWNERS file on
the default branch as the last sync that reported it stored it
(`.github/CODEOWNERS`, `CODEOWNERS` or `docs/CODEOWNERS`, see the
[platform sync contract](../ingest/platform-sync.md)). It is `null` when the
repository has none or none has been reported yet. It is part of the entry and
follows the same visibility rule. The field is optional in the schema, so
adding it keeps the compatibility version.

## Owner administration

`viewer_administers_owner` is `true` when the viewer administers the owner of
the entry's repository by the [owner administration rule](viewer-access.md#owner-administration),
and `false` otherwise. It is independent of `viewer_administers`. The field is
optional in the schema, so adding it keeps the compatibility version.

## Custom properties

`properties_coverage` states whether the custom properties of the repository
are known, as the last sync that reported them stored it (see the
[platform sync contract](../ingest/platform-sync.md)): `known`, `unknown` when
the collector could not read them, and `null` when none has been reported yet.
While they are not `known`, the classes and filters that use a property cannot
place the repository. The values themselves are not part of the entry. The
field is optional in the schema, so adding it keeps the compatibility version.

## Heartbeat and status

Each entry's `heartbeat_completed_at` is the completion time of the
latest heartbeat covering its platform, host and owner-wide or exact
repository scope. The field is `null` when no heartbeat covers the entry.
An unrelated heartbeat cannot refresh a repository's status.

The top-level `heartbeat.completed_at` is the oldest non-null covering
completion time among the entries that are neither archived nor deleted, or `null` when none exists.
Its `stale` flag is true when that time is absent or older than the
configured threshold. Each entry applies the threshold to its own
covering heartbeat.

Apply the status ladder in this order (why:DEC-0024).

| State | Token | Condition |
| --- | --- | --- |
| `unknown` | `status-not-run` | No covering heartbeat or the covering heartbeat is older than the staleness threshold. |
| `never_integrated` | `status-failed` | No attestation contains `check`. |
| `unknown` | `status-not-run` | No head has been observed. |
| `current` | `status-passed` | The latest observed head has direct check evidence. |
| `pending` | `status-allowed` | The head lacks direct evidence and the grace period has not elapsed. |
| `overdue` | `status-warning` | The head lacks direct evidence and the grace period has elapsed. |

The head is the latest stored default-branch observation, ordered by
descending observation time, then descending branch and commit. Its
`direct_evidence` flag uses the exact repository and commit match of
[commit evidence](commit-evidence.md), independently of the verdict.
The summary `latest_check` selects the newest attestation containing
`check` by receipt time and then identifier, across all commits.
`last_evidence_at` is the receipt time of that attestation.

`failed_rules` of `latest_check` names the rules whose results have the status
`ERROR` or `FAIL`: the first 10 of them in `entries`, errors first and then in
the order of the results, and their number in `total`. Each has the `status`
and the `source`, `path`, `id` and `version` as reported; a result without
rule metadata has the reported rule ID as `id` and empty other fields. The
field is optional in the schema, so adding it keeps the compatibility version.

With the query parameter `verdict=true`, given at most once and only with that
value (`400` otherwise), `head` also has the `verdict` that the
[commit verdict](commit-verdict.md) states today for its commit, with the
`state` and the counts and without the Rule Sets. Without the parameter there
is no such field and the read costs what it did before. The parameter and the
field are optional, so adding them keeps the compatibility version.

`observed_heads_since_evidence` counts observations after the newest
observation with direct evidence, or all observations when none has
direct evidence. It is a lower bound based on sampled heads. When
check evidence exists but the latest head lacks it, `pending_since`
is the first of those observations and `pending_age_seconds` is the
elapsed whole seconds since then. These fields are available even
when the heartbeat is stale. They are `null` if no check evidence
exists or there are no observations after the last evidenced head.

`overdue_step` and `overdue_steps` are `null` outside `overdue`.
`overdue_step` is the one-based index of the last configured step start
reached after the grace period. Step 1 starts at zero seconds overdue.
`overdue_steps` is the number of configured step starts.
See the [configuration defaults](../../../README.md#running).

`since` is the start of the interval of the status history in which the
repository's status holds (why:DEC-0072). The history records the state on
the ladder without regard to the heartbeat, its overdue step, and the
`overall` verdict of `latest_check`, and it starts a new interval when any
of them changes. `since` is `null` when the heartbeat is stale, and when the
history has no interval for the current status, which is the case before
the ledger first recorded one after the history began. The field is optional
in the schema, so adding it keeps the compatibility version.

## Policy

Each entry may include `policy`, the summary of the repository against the
governance policies bound to its owner (why:DEC-0066). It is `null`
when no Rule Set is in force for the repository, which includes an archived
repository. Otherwise `outcome` is the worst outcome of the required Rule
Sets, the first of `no_evidence`, `missing`, `outdated`, `failing`, `waived`
and `met`, and `reasons` lists each required Rule Set that is not met with its
`set` (source, directory and identifier) and `outcome`, worst first, then by
source, directory and identifier; a waived Rule Set also carries the `reason`
and `expires` date of its waiver. `reasons` is empty for `met`. The outcomes
are those of the [repository policy read](repository-policy.md), whose
evaluation the summary shares. The summary is the newest kept row that applies at the time
of the read, so that a stage takes force and a waiver expires at its date without a recomputation. The field is optional in the schema, so adding
it keeps the compatibility version.

`policy` may include `unmet_since`, the time since which the Rule Sets in
`reasons` that are `failing`, `missing` or `outdated` are unmet: the earliest
of their starts, where the start of a Rule Set is its `since` in the
[repository policy read](repository-policy.md), the newest state interval of
the Rule Set that has begun, when it records that outcome. The date is kept
with the summary row: for a row that takes force later, the start of a Rule
Set is the interval begun at the start of its date. It is `null` when
no reason has one of these outcomes, for `met` or only `waived` and
`no_evidence` reasons, when one of these reasons has no such interval, so
that the age is unknown rather than too small, and for a row kept before the
field existed until the backfill of the ledger has recomputed it.
`policy_next` carries no such field. The field is optional in the schema, so adding it keeps the
compatibility version.

A `failing` entry of the `reasons` of `policy` also has `members`, the members
of the Rule Set that keep it from passing in the bound version the outcome
rests on, as the [Rule Set compliance](rule-set-compliance.md) names them: the
first 10 in `entries` and their number in `total`, which is `0` when that
version is not registered. No other entry and none of `policy_next` has the
field. It is optional in the schema, so adding it keeps the compatibility
version.

Each entry may also include `policy_next`, the next change of the summary:
the kept row with the earliest date after the date of the read, with its
`date` and the `outcome` and `reasons` of the summary from that date on, as
`policy` describes them. A row starts at each date at which a stage takes
force or a waiver expires. `policy_next` is present also when `policy` is
`null` because no stage is in force yet, and `null` when the repository has
no later row. An `outcome` other than `met` and `waived` means that the
repository is not ready for the change (why:DEC-0046). The field is optional
in the schema, so adding it keeps the compatibility version.

With the query parameter `policy_changes=true`, given at most once and only
with that value (`400` otherwise), each entry also has `policy_changes`, every
later change of what the policies require of the repository, ordered by `date`,
then by the Rule Set. A change of the `kind` `stage` is a date after today on
which a stage raises the strictest minimum version of the `set` above every
earlier one, as the [repository policy read](repository-policy.md) announces
it, and one of the `kind` `waiver_end` is the date on which the waiver of the
`set` expires while a stage in force then requires it. `minimum_version` is the
strictest minimum in force from that date on, and `outcome` that of the Rule
Set in the summary row that starts then, on the evidence of today; `ready` is
`true` for `met` and `waived`. The list is empty when there is no later change.
Without the parameter there is no such field. The parameter and the field are
optional, so adding them keeps the compatibility version.

## Latest reports

`latest_release` selects the newest recorded release by receipt time,
then descending version. `latest_deployment` selects the event with
this repository as the subject by receipt time, then descending event
ID. Its owner and name identify the deployment target. A summary is
`null` when no applicable fact exists. The same applies to missing
`latest_check` and `head` values.

The read leaves all stored data unchanged. Timestamps follow
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).
Consumers must escape stored text for display and present attestations,
releases and deployments as reported by their senders.

## Policy assignment filter

The query parameters `policy_source`, `policy_path`, `policy_ref` and
`assignment` name an assignment of the
[policy compliance summary](policy-summary.md) by the policy repository,
directory, branch and the position of the assignment, with the repository under
a name by which the viewer [finds the policy](../README.md#names-of-repositories).
With them the overview
contains only the entries of the visible, non-archived repositories in the
scope of that assignment. The optional `outcome` (`no_evidence`, `missing`,
`outdated`, `failing`, `waived` or `met`) narrows them to the repositories with that
outcome against the stage in force of the assignment, the outcome the summary
counts. A repository of an assignment of which no stage is in force has no
outcome. Naming only part of the assignment, an outcome without an assignment,
an unknown outcome or a negative position returns `400`. The heartbeat summary
covers the returned entries. The parameters are optional, so adding them keeps
the compatibility version.

## Class and property filters

The query parameters `class_source`, `class_path`, `class_ref` and `class_id`
name a class of a policy, and `property` and `value` a custom property value,
with the values, the members and the `400` cases of the class and custom
property filters of the report
[selection](compliance-report.md#scope-and-period): all four class parameters
or none, both property parameters or neither, each value in its format, and
every parameter at most once. With them the overview contains only the entries
of the visible repositories that the filter selects today. Over a class it
lists exactly the repositories that the [policy compliance summary](policy-summary.md)
counts as `members` of that class; archived and deleted repositories belong to
no class, also when they are included. A property filter selects archived
repositories only with `include_archived=true`. The filters combine with each
other, with `include_archived` and with the policy assignment filter, all with
AND, and the heartbeat summary covers the returned entries. The parameters are
optional, so adding them keeps the compatibility version.
