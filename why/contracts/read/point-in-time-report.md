# Point in time report

`GET /v1/reports/point-in-time?repository=…&date=…` states what applied to one
repository at the end of a day and its state then (why:DEC-0048). `repository`
and `date` follow the rules of the
[compliance over time report](compliance-report.md#scope-and-period) for a
repository scope and for `to`. The [response schema](point-in-time-report.schema.json)
defines the shape and [api.yaml](api.yaml) the compatibility version.

`repositories` is `1` for a repository the viewer can see and `0` for any
other, including an unknown one, which has `history` `false`, no `status` or
`monitoring` and empty lists.

The evaluation is the one of the [repository policy read](repository-policy.md)
as it stood at the end of the day:

- `policies`: the policies whose binding by the repository's owner was in force
  then, ordered by source, path and ref, each at the highest version registered
  by then, with the identifiers of its `classes` that the repository belonged
  to. Property classes use the properties last observed by then. Whether the
  repository is archived or a fork has no history and is taken as it is now.
- `sets`: the Rule Sets those policies required of the repository then, ordered
  by source, path and ID, with the strictest `minimum_version` in force, its
  `stage_date`, `policy` and `assignment`, and the `waiver` in force, as the
  repository policy read chooses them. `outcome` is the recorded outcome of the
  Rule Set then, or `null` when none was recorded.

`history` states whether the history of the repository had begun by the end of
the day. `status` is the recorded status then, with its `state`, the `verdict`
of the check it records and the overdue `step`, or `null` without history.
`monitoring` is the monitoring mode and note set then, or `null` under full
monitoring.

`check` names the check attestation in force at the end of the day, with its
`id`, `commit`, `overall` verdict and `received_at`, or `null` when no check had
been recorded by then. In force is the attestation that the `latest_check` of
the [repository overview](repository-overview.md) would have selected then: the
newest attestation with a commit whose execution points contain `check`, by
receipt time and then identifier, across all commits, received before the end
of the day. Attestations are appended and never changed, so this is exact for
every past day; nothing of it depends on what the platform reported then, such
as the head of the default branch. For today it is the current `latest_check`.
The field is optional in the schema, so adding it keeps the compatibility
version.

| Status | Meaning |
| --- | --- |
| `200` | The report. |
| `400` | `repository` or `date` is missing or invalid, or a parameter is repeated or unknown. |

The read changes no stored data.
