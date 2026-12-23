# Policy registration history

`GET /v1/policy-registrations?source=…&path=…&ref=…` reads one policy source.
Each query parameter is required, with the same format as on
[registration](../ingest/policy-registration.md).
As on other reads, the caller supplies `X-Viewer-Id`.

The [response](policy-registrations.schema.json) contains `registrations`, the
states of the source, the one registered last first, each with its
`registration` identifier, the `version` it declares or `null`, `commit`,
`digest` and UTC `registered_at`. `current` gives the `registration` of the
current state (why:DEC-0065). A registration copied from the storage by version
that never became current is listed and never named. An unknown source or a
source in a repository the viewer cannot see returns an empty list and a null
`current`.

## Policy states in other reads

Every read that names a policy state carries `registration`, the
identifier of the state, its `commit`, its `registered_at` and its declared
`version`, which is `null` when the state declares none. The commit is the one that first
registered the content in force.
