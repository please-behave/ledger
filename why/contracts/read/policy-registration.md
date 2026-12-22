# Registered policy state

`GET /v1/policy-registrations/detail?source=…&path=…&ref=…&registration=…` reads
one registered state of a policy whole. `source`, `path` and `ref` are required,
with the same format as on [registration](../ingest/policy-registration.md) and
on the [registration history](policy-registrations.md), together with exactly one
of `registration`, the identifier of the state, and `version`, a version as in the
[policy document](../ingest/policy-document.md). A version is matched
numerically, so that `A.B` and `A.B.0` name the same version; of several states
with it, it names the one current last. `version` stays until its consumer reads
by `registration`. As on
other reads, the caller supplies `X-Viewer-Id`. A missing, repeated, unknown or
invalid parameter returns `400`.

An unknown source, an unknown registration or version and a source in a repository the viewer
cannot see return `404`, so that an invisible source reads as unknown
([visibility](viewer-access.md#visibility)).

The [response](policy-registration.schema.json) holds the `source`, `path` and
`ref` as registered, and the `registration`, `version` as spelled when
registered or `null`, `commit`, `digest` and UTC `registered_at` of an entry of
the [registration history](policy-registrations.md). `document` is the
[policy document](../ingest/policy-document.md) as registered. Repository
identities in it stay as submitted; the classes and waivers match repositories
ignoring case, as the policy document contract says.

The read changes no stored data.
