# Policy compliance summary

`GET /v1/policy-bindings/summary?platform=…&host=…&owner=…` addresses an owner
by the same fields as on [binding writes](../ingest/policy-bindings.md). The
caller supplies `X-Viewer-Id`. The compatibility version is in
[api.yaml](api.yaml) and the [response schema](policy-summary.schema.json)
defines the shape. Missing or unknown parameters return `400`.

`policies` holds the policies the owner binds, each at its highest registered
version, ordered by source, directory and branch. A policy bound by several
owners is summarized for each owner's own repositories only. An owner of whom
the viewer sees no repository, an unknown owner and an owner without bindings
return an empty list, so that the answer tells none of them apart
([visibility](viewer-access.md#visibility)).

## Classes

`classes` lists every class of the policy, ordered by identifier, with its
`type` and the number of `members`: the visible repositories of the owner that
belong to it as the [repository policy read](repository-policy.md#evaluation)
decides. A class with no members, for example one that names a misspelled
property, has `0`.

A class of type `attribute` also has `unknown`: the number of visible,
non-archived repositories of the owner that are not forks and whose property
values are unknown ([platform sync](../ingest/platform-sync.md)). They match no
property class, so the class may select more repositories than `members`
counts once their values are known. The number is the same for every such class
of the owner. Other classes have no `unknown`.

## Assignments

`assignments` is ordered by position. Each has its `position` in the policy,
its Rule Set `set` and the identifiers of its `classes`.

`stage` is the stage of the assignment in force today in UTC, with its `date`
and `minimum_version`, or `null` when none is yet. `repositories` is the number
of visible, non-archived repositories in the scope of the assignment. `outcomes`
counts those repositories per outcome of the
[repository policy read](repository-policy.md#outcomes), judged against the
minimum of `stage` alone, which can be lower than the minimum in force for a
repository that another assignment also requires. A repository whose Rule Set is
waived counts as `waived`. It is `null` when `stage` is
`null`.

`next` is the earliest stage of the assignment that is not yet in force, with its
`date` and `minimum_version`, or `null` when none follows. `ready` and
`not_ready` count the repositories of the scope that a registered, complete
bound version of the Rule Set at least as high as that minimum, in the newest
check attestation, would meet, and those that would not.

## Source

The counts are read from the kept requirements of each repository and the kept
Rule Set completeness (why:DEC-0008), so that the read evaluates no policy of
any repository. The class members are counted over the visible repositories of
the owner. The read changes no stored data.

Consumers must escape the source fields for display. The filter that lists the
repositories behind a count is described with the
[repository overview](repository-overview.md#policy-assignment-filter).
