# Deployments of a scope in a period

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [deployments-report.schema.json](deployments-report.schema.json)
defines the response.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

`GET /v1/reports/deployments` lists the deployment events that the ledger
received within a period for the repositories of a scope, also those that a
later deployment replaced. It takes the scope and period parameters of the
[releases of a scope](releases-report.md) with the same accepted scopes and
errors. Only repositories the viewer can see
([visibility](viewer-access.md#visibility)) count; a scope without one returns
an empty list.

A deployment belongs to the period when the ledger received it on one of its
days. `entries` lists them by descending receipt time, then descending event
ID, at most 500; `total` states how many there are. The ledger records an event
only when a deployment changes what runs on the target, as the
[deployment fact](../ingest/deployment-fact.md) states.

Each entry has the metadata of the [current deployments](deployments.md),
without `state` and `evidence`: `version` or `reported_commit` as reported, and
the `commit` that ran, resolved from the release fact when the read runs or
`null` when that release is not recorded. `current` is whether the event is
still the current deployment of its target and repository. `verdict` is the one
that the current deployments state on request.

The read changes no stored data.
