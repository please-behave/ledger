# Releases of a scope in a period

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [releases-report.schema.json](releases-report.schema.json)
defines the response.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

`GET /v1/reports/releases` lists the releases that the ledger received within
a period for the repositories of a scope. It takes the scope and period
parameters of the reports, under the shared rules of
[scope and period](compliance-report.md#scope-and-period): one repository or
an attribute selection (every visible repository, an organization, the
viewer's own, a class, a custom property). A policy or Rule Set scope, and a
missing, repeated, unknown or invalid parameter, return `400`. Only
repositories the viewer can see ([visibility](viewer-access.md#visibility))
count; a scope without one returns an empty list.

A release belongs to the period when the ledger received it on one of its
UTC days. `entries` lists them newest first, ordered like the
[release lists](releases.md), at most 500; `total` states how many there are.
Each entry has the release metadata of the release lists, without `evidence`,
and its `verdict`.

## Verdict

The `verdict` states whether a release was evidenced in full. It counts apart,
for the UTC day on which the ledger received the release:

- `required`: the Rule Sets that the policies in force at the end of that day
  required of the repository, as the [point in time](point-in-time-report.md)
  report evaluates them, each with its strictest minimum version;
- `waived`: those of them with a waiver in force that day;
- `met`: the others for which the newest check attestation of exactly the
  release commit, selected as for the [commit evidence](commit-evidence.md),
  binds a version at or above the minimum that is complete.

`state` is `full` when `met` plus `waived` equals `required`, which includes a
repository with nothing required, and `not_full` otherwise. It is
`not_knowable`, with the three counts `null`, when no check attestation of the
commit is recorded or the repository has no recorded state by the end of that
day, so that nothing can be said about what was required.

Two limits apply. A stage that starts later on the release day counts as
required, because the evaluation is that of the end of the day. Whether a
version is complete is judged against the Rules and Rule Sets registered when
the read runs, as for the commit evidence, so a later registration can change
a verdict.

The releases of one response are evaluated together, once per repository and
day. The [release detail](release.md) always states the same verdict, and the
[latest releases](latest-releases.md) and the [release history](releases.md)
state it on request.
