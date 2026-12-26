# Registered policy state

`GET /v1/policy-registrations/detail?source=…&path=…&ref=…&registration=…` reads
one registered state of a policy whole. `source`, `path` and `ref` are required,
with the same format as on [registration](../ingest/policy-registration.md) and
on the [registration history](policy-registrations.md), and so is
`registration`, the identifier of the state. As on other reads, the caller
supplies `X-Viewer-Id`. A missing, repeated, unknown or invalid parameter
returns `400`.

An unknown source or registration and a source in a repository the viewer
cannot see return `404`, so that an invisible source reads as unknown
([visibility](viewer-access.md#visibility)).

The [response](policy-registration.schema.json) holds the current name of the
repository as `source`, the `path` and the `ref`, and the `registration`,
`version` as spelled when registered or `null`, `commit`, `digest` and UTC
`registered_at` of an entry of the [registration
history](policy-registrations.md). `document` is the [policy
document](../ingest/policy-document.md) as registered. Repository identities
in it stay as submitted; the classes and waivers match repositories ignoring
case, as the policy document contract says.

The read changes no stored data.
