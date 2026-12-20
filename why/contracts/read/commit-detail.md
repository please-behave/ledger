# Commit detail

`GET /v1/commits/detail` takes the required `repository` and `commit` query
parameters. URL-encode the repository identity and supply the full
40- or 64-digit hexadecimal commit ID. The repository is matched ignoring
case and the commit as stored.

| Status | Meaning |
| --- | --- |
| `200` | An array of up to 100 matching attestations. An unknown repository or commit, or a repository the viewer cannot see ([visibility](viewer-access.md#visibility)), returns an empty array. |
| `400` | A parameter is missing, repeated or unknown, the repository is empty or contains a NUL character, or the commit ID is malformed. |

An attestation matches if its reported `commit` or its resolved `linked_commit`
equals the requested commit. The newest stored link matching the attestation's
run ID, repository and sender label supplies `linked_commit`, so a run linked
again to a later commit no longer matches its earlier one. An attestation
matching both fields appears once. Results span all execution points and are
ordered by attestation ID from greatest to smallest, newest first.

Each entry includes the [history summary](history.md) and the
[`results` from attestation detail](attestation.md) in reported order.
Its `auth_method` is `null` when the attestation recorded no authentication
method: "not recorded", never "not authenticated".
The [response schema](commit-detail.schema.json) defines the response, and
[api.yaml](api.yaml) declares the compatibility version.
