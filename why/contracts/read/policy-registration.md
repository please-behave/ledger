# Registered policy version

`GET /v1/policy-registrations/detail?source=…&path=…&ref=…&version=…` reads one
registered policy version whole. `source`, `path` and `ref` are required, with
the same format as on [registration](../ingest/policy-registration.md) and on
the [registration history](policy-registrations.md). `version` is required, a
version as in the [policy document](../ingest/policy-document.md), and is
matched numerically, so that `A.B` and `A.B.0` name the same version. As on
other reads, the caller supplies `X-Viewer-Id`. A missing, repeated, unknown or
invalid parameter returns `400`.

An unknown source, an unknown version and a source in a repository the viewer
cannot see return `404`, so that an invisible source reads as unknown
([visibility](viewer-access.md#visibility)).

The [response](policy-registration.schema.json) holds the `source`, `path` and
`ref` as registered, the `version` as spelled when registered, and the
`commit`, `digest` and UTC `registered_at` of an entry of the
[registration history](policy-registrations.md). `document` is the
[policy document](../ingest/policy-document.md) as registered, for every
registered version. Repository identities in it stay as submitted; the classes
and waivers match repositories ignoring case, as the policy document contract
says.

The read changes no stored data.
