# Release history

`GET /v1/releases?repository=<repository>` returns recorded releases for the
specified repository. The compatibility version is in [api.yaml](api.yaml).
The [response schema](releases.schema.json) defines the list entries and cursor.

Both release lists return a JSON array ordered by descending receipt time.
Ties are broken by descending repository and version text. Versions are
opaque, so their text only determines order when receipt times tie. Each
entry includes the repository, version, commit, authenticated sender,
authentication method and receipt time. The timestamp follows
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).

The `evidence` field is `null` when no attestation qualifies. Otherwise it
contains the evidence attestation's `overall` status and the
`completed_rule_sets` for that attestation, ordered by source, path, ID and
numeric major, minor and patch (an omitted patch is zero). The sets carry
their identity, version and display name.
Evidence is computed at read time using the [commit evidence](commit-evidence.md)
selection and completeness rules. Evidence for other commits or repositories
does not contribute.

Both lists accept `limit` from 1 to 200, defaulting to 100, and an exclusive
`before` cursor. For the next page, URL-encode a JSON object with the last
entry's `repository` and `version`. The ledger uses the stored receipt time
of that release for the cursor. A cursor must belong to one of the requested
repositories when the query specifies any. Keep the same filters for
subsequent pages. Evidence can change between requests as attestations arrive.

## Verdict

With `verdict=true`, given at most once and only with that value, each entry
also carries the `verdict` of the release as the
[releases of a scope](releases-report.md#verdict) state it, evaluated for the
whole page at once. Without the parameter, entries have no `verdict` field
and the read costs what it did before.

## Filters

Both lists accept the following repeatable filters using the shared
[filter parameter form](history.md#filter-parameters).

| Query parameter | Meaning |
| --- | --- |
| `sender` | Matches the exact stored sender of the release fact. |
| `evidence` | Matches the selected evidence attestation's overall status (`PASS`, `FAIL` or `ERROR`). Use `none` to match a release with `null` evidence. |
| `q` | Splits the value on Unicode whitespace. Each term must occur as a literal, case-insensitive substring in the repository, version or release sender. Different terms may match different fields. |

History requires exactly one `repository`. Latest accepts it as an optional
repeatable filter. The [schema](releases.schema.json) describes the decoded
repeatable values in `$defs.filters`.

All filters apply before the page limit. When filtering by evidence, the
ledger checks the top qualifying attestation's status for each candidate
considered, then computes Rule Set completeness only for the returned page.
PostgreSQL cancels the evidence-filtered page query after two seconds.

| Status | Meaning |
| --- | --- |
| `200` | A page of release summaries. An unknown repository, a repository the viewer cannot see ([visibility](viewer-access.md#visibility)) or an exhausted page yields an empty array. |
| `400` | A required parameter is missing, a single-valued parameter such as `verdict` is repeated, a parameter is unknown or invalid, or the cursor does not identify a recorded release in scope. |
| `503` | An evidence-filtered page query exceeded its time budget. |

URL-encode repository and version values. Both are matched as stored and
have the same constraints as the [release fact](../ingest/release-fact.md).
The reads leave stored data unchanged. Consumers must escape stored text
for display and present evidence as reported by the sender.
