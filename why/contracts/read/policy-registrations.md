# Policy registration history

`GET /v1/policy-registrations?source=…&path=…&ref=…` reads one policy source.
Each query parameter is required, with the same format as on
[registration](../ingest/policy-registration.md).
As on other reads, the caller supplies `X-Viewer-Id`.

The [response](policy-registrations.schema.json) contains `registrations` in
descending numeric version order, with the original `version`, `commit`,
`digest` and UTC `registered_at` for each entry. `highest_version` gives the
first entry's declared version. An unknown source or a source in a repository
the viewer cannot see returns an empty list and a null highest version.
