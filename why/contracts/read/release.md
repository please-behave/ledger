# Release detail

`GET /v1/releases/detail?repository=<repository>&version=<version>` takes
the URL-encoded repository and opaque version. Both are matched as stored
and have the same constraints as the [release fact](../ingest/release-fact.md).
The compatibility version is in [api.yaml](api.yaml), and the
[response schema](release.schema.json) defines the release object.

| Status | Meaning |
| --- | --- |
| `200` | The stored release and its commit evidence. |
| `400` | A parameter is missing, repeated, unknown or invalid. |
| `404` | The repository and version do not identify a recorded release, or the viewer cannot see the repository ([visibility](viewer-access.md#visibility)). |

The response has the same release metadata as the [release history](releases.md).
Its `evidence` field contains the full [commit evidence](commit-evidence.md)
for the stored repository and commit, or `null` when no attestation qualifies.
A later attestation can change the evidence on a subsequent read without
changing the stored release. The `verdict` states whether the release was
evidenced in full, as the [releases of a scope](releases-report.md#verdict)
state it.

On the detail, `verdict.sets` lists the required Rule Sets that the counts add
up from, ordered by source, path and ID: an empty list when nothing was
required, and `null` when the state is `not_knowable`. Each entry has:

| Field | Meaning |
| --- | --- |
| `set` | The Rule Set: `source`, `path` and `id`. |
| `minimum_version` | The strictest minimum version in force on the release day. |
| `policy` | The policy that requires it, with `source`, `path`, `ref` and `version`, as the [point in time](point-in-time-report.md) report names it. |
| `waiver` | The waiver in force that day, with `reason` and `expires`, or `null`. |
| `met` | Whether the Rule Set counts as met: not waived, and the bound version is complete and at or above the minimum. |
| `bound` | What the check attestation of the release commit binds of the Rule Set: the `version`, and whether it is `complete`, judged against the registrations when the read runs, or `null` when it binds none. Of several bound versions, it is the one the policy evaluation takes: one at or above the minimum first, then a complete one, then the highest. |

A set that is failing, that is not waived and whose bound version is at or
above the minimum but not complete, also has `non_passing_members` as the
[commit evidence](commit-evidence.md) names them; the list is empty when the
bound version is not registered. No other set has the field. It is optional in
the schema, so adding it keeps the compatibility version.

`required` is the length of the list, `waived` the entries with a waiver and
`met` those that are met. A client derives its own words for the entries from
these facts. The read leaves stored data unchanged.
