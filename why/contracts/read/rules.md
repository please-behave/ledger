# Registered rules

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [rules.schema.json](rules.schema.json) defines the response.

`GET /v1/rules` returns `200` and a JSON array with one summary per rule
identity. Each summary describes the greatest registered version, comparing
major, minor and patch numerically, with an omitted patch treated as zero. Its `owner` is that version's
[first registering sender](rule.md), as stored. The display name is that
version's stored name, or its local ID if the name is absent. The ledger
sorts by display name in ascending Unicode code point order after Unicode
simple lowercase mapping. It breaks ties by source, path and ID in ascending
code point order, comparing those fields as stored. An empty page returns an
empty array.

Each summary's `rule_sets` array lists the Rule Set identities whose
numerically greatest registered version contains the exact rule version in
the summary. The ledger selects those Rule Set versions from the
registrations visible when it reads the page. Each entry contains the set's
`source`, `path`, `id`, `version` and display `name`, which falls back to
the set ID when absent. Entries are ordered by source, path and ID in
ascending code point order. A rule with no matching Rule Set has an empty
array. Membership includes rules registered as disabled in a set.

| Query parameter | Meaning |
| --- | --- |
| `limit` | The maximum number of summaries, an integer from 1 to 200. Defaults to 100. |
| `include_archived` | The optional boolean `true` or `false`. Archived rules appear only when it is `true`. Defaults to `false`. |
| `q` | An optional search term of 1 to 256 characters without a NUL character. See below. |
| `before` | A URL-encoded JSON object containing `source`, `path`, `id`, `version` and `scan` from the last summary. Only summaries strictly after that rule in the documented order are returned. Omit it to start a new scan. |

Each summary has `archived` ([DEC-0005](../../decisions/DEC-0005.yaml)). It is
`true` when the rule was a member of a Rule Set version and its newest
version is a member of no version of a Rule Set that is not archived, as
[registered Rule Sets](rule-sets.md) define it. A rule that never belonged to a
Rule Set has `archived: false`. Whether a Rule Set is archived follows the
viewer's [visibility](viewer-access.md#visibility), as
[registered Rule Sets](rule-sets.md) state. Archived rules appear only when
`include_archived` is `true`, and the filter applies before the page limit.

Without `q`, a summary describes the greatest registered version. With `q`,
the ledger considers every registered version of a rule and keeps those whose
name, local ID or description contains the term, ignoring case by Unicode simple
lowercase mapping. The summary then describes the greatest of these versions,
and `latest_version` names the greatest registered version when it differs
from `version`. The field is absent otherwise. The display name, the order
and the cursor use the summarized version, and `rule_sets` lists the sets of
that exact version. A rule matches the term in at most one entry.

The four rule fields are strings. The ledger uses the registered version to
recover the display name, so the consumer does not have to send the name back.
The `scan` object contains `through` (the inclusive registration time bound
in integer microseconds since the Unix epoch) and `registrations` (the number
of registrations in that scan). Copy those values unchanged. The response
schema also defines the decoded cursor.

A scan reads the registrations visible on its first page. Later registrations
beyond the time bound do not affect that scan, including new versions that
rename a rule. If another registration becomes visible at or before the bound,
the cursor is invalid and the consumer can start a new scan. The ledger
returns `400` for an invalid limit, cursor, `include_archived` or `q`, repeated
parameters or unknown parameters. A cursor must come from a read with the same `q` and name the version the
read summarizes (A.B and A.B.0 are equivalent); a cursor that names an older matching version is invalid.
A page shorter than the limit ends the scan.

The read changes nothing. The ledger returns texts as stored. Consumers must
treat them as untrusted data and escape them for the display context. For all
versions of one identity, see [Registered rule versions](rule.md).

The `owner` and `rule_sets` fields are optional additions; consumers that ignore additional response fields remain compatible.
`archived` is required from API version 5, and `latest_version` is optional.
