# Verdict of a commit

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml), and the
[response schema](commit-verdict.schema.json) defines the response.

`GET /v1/repositories/commit-verdict` states the verdict that a release of
exactly this commit would get if the ledger received it today. It takes the
required `repository` and `commit` query parameters with the constraints and
the matching of the [commit evidence](commit-evidence.md).

| Status | Meaning |
| --- | --- |
| `200` | The verdict. |
| `400` | A parameter is missing, repeated or unknown, the commit ID is malformed, or the repository contains a NUL character. |

The response holds `day`, the current day in the
[time zone of the ledger](viewer-access.md#time-zone), and the `state`, `required`,
`met`, `waived` and `sets` of the `verdict` of the
[release detail](release.md), evaluated as
[the releases of a scope state it](releases-report.md#verdict), with the
policies in force at the end of `day`. A set that is failing, that is not
waived and whose bound version is at or above the minimum but not complete,
also has `non_passing_members` as the [commit evidence](commit-evidence.md)
names them; the list is empty when the bound version is not registered. No
other set has the field.

The `state` is `not_knowable` also for a repository the viewer cannot see
([visibility](viewer-access.md#visibility)) and for an unknown one, so that the
response tells none of these cases apart.

The read is information for people. It is no gate and offers nothing to
pipelines
([why:DEC-0050](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0050.yaml)).
It changes no stored data.
