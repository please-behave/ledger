# Repository policy

`GET /v1/repositories/policy?repository=…` names a repository by its key
(`host/owner/name`). The caller supplies `X-Viewer-Id`. An empty value or a
value with a NUL character returns `400`. The compatibility version is in
[api.yaml](api.yaml) and the [response schema](repository-policy.schema.json)
defines the shape.

A repository the viewer cannot see, an unknown repository and an archived,
deleted or [unverified](viewer-access.md#unverified-repositories) repository return `200` with an empty `sets` list, so that the answer tells
none of them apart ([visibility](viewer-access.md#visibility)).

## Evaluation

The read evaluates the repository at the current time over the active
bindings of its owner, each policy in its current state
(why:DEC-0066, why:DEC-0065). A policy bound by several owners applies to each owner's own
repositories only.

An assignment applies to the repository when it belongs to one of the
assignment's classes. The class `all` selects every repository of the owner
that is not a fork. A property class selects a repository that is not a fork
when the stored property values are known and the named property equals any
listed value, or for a list of values has any value in common with the listed
ones. Comparison is exact. A repository whose values are unknown matches no
property class. A list selects the repositories to which the names in it
[lead](../README.md#names-of-repositories), ignoring case, forks included, so
that a rename changes nothing. An archived or deleted repository is in no scope.

A stage is in force from the day of its date, counted in the
[time zone of the ledger](viewer-access.md#time-zone), and the stage of
an assignment with the latest date in force applies. For each Rule Set the
highest minimum version over the applying assignments is the minimum in force.
Among equal minimums the earliest stage date, then the lowest policy source
as bound, directory, branch and assignment position name the source, which is
shown as the viewer [may read it](../README.md#names-of-repositories).

Waivers of the active policy states of the owner apply to the owner's own
repositories. A waiver is in force until the day before its `expires` date,
and only for a repository and Rule Set that an applying assignment
requires; a waiver for a repository outside every class, or for a Rule Set
that no applying assignment requires of it, has no effect. A waiver in any of
these policies waives the repository and Rule Set as a whole, whichever
policy sets the minimum. Of several waivers for one repository and Rule Set,
the one with the latest expiry applies, then the one of the lowest policy
source, directory and branch.

Announced stages are those that are not yet in force. For each date of an
announced stage of an applying assignment, the minimum at that date is the
highest minimum over the applying assignments, each with its stage in force at
that date. Only a date at which this minimum exceeds the one before it,
beginning with the minimum in force, is reported.

## Outcomes

The outcome of a Rule Set with a minimum in force is evaluated against the
newest attestation containing `check`, with the completeness the ledger keeps
(why:DEC-0073):

| Outcome | Condition |
| --- | --- |
| `no_evidence` | The repository has no attestation containing `check`. |
| `missing` | That attestation does not bind the Rule Set at `check`. |
| `outdated` | No bound version of the Rule Set reaches the minimum. |
| `failing` | A bound version reaches the minimum, but none of them that does is registered and complete. |
| `met` | A bound version reaches the minimum, is registered and complete. |
| `waived` | A waiver is in force for the repository and Rule Set, whatever the outcome above would be. |

Every outcome other than `no_evidence` and `null` rests on `latest_check`; for
`waived` it is the attestation the outcome without the waiver would rest on.
`latest_check` is that attestation, named once for the response: its `id`,
`commit`, `overall` verdict and `received_at`, as in the `latest_check` of the
[repository overview](repository-overview.md), which selects it the same way.
It is `null` when the repository has no attestation containing `check`, and
for a repository the viewer cannot see, an unknown one and an archived one.
The field is optional in the schema, so adding it keeps the compatibility
version.

Versions compare by numeric major, minor and patch, with an omitted patch
counted as zero. A Rule Set required only by an announced stage has `outcome`,
`minimum`, `bound_version` and `since` `null`.

`since` is the start of the interval of the history of the Rule Set's outcome
for the repository in which the outcome holds (why:DEC-0072), or `null` when
the history has no interval for it, which is the case before the ledger first
recorded one after the history began. The field is optional in the schema, so
adding it keeps the compatibility version.

## Sets

`sets` is ordered by source, path and ID of the Rule Set. `minimum` gives the
version of the Rule Set in force, the date of its stage, and its source: the
policy repository, directory, branch and
[state](policy-registrations.md#policy-states-in-other-reads), and the position
of the assignment in the policy. `bound_version` is the version the outcome rests on: the highest
bound version that reaches the minimum and, failing that, the highest bound
version, or `null` when none is bound. `non_passing_members` are those of the
[compliance contract](rule-set-compliance.md) for that version. Each announced
stage reports whether the repository would be met by it, which is the case
when a registered, complete version of the Rule Set at least as high as its
minimum is bound at `check`.

`waiver` is the waiver in force for the Rule Set, or `null`: its `reason`, its
`expires` date, the policy repository, directory, branch and state that
declares it, and whether the repository is `ready` for its expiry, which is
previewed like an announced stage against the minimum in force on the expiry
date, merged over the applying assignments. Without a stage in force on that
date the repository is ready.

Consumers must escape the stored text for display. The read changes no stored
data.
