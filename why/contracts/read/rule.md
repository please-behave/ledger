# Registered rule versions

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [rule.schema.json](rule.schema.json) defines the response.

`GET /v1/rules/detail` takes the three required query parameters `source`,
`path` and `id`. URL-encode each value as a query parameter so characters
such as slashes, ampersands and plus signs survive transport. The identity
fields follow the [registration contract](../ingest/rule-registration.md).

An optional `version` query parameter restricts the array to the matching
version, treating A.B and A.B.0 as equivalent. The response preserves the
stored version spelling.

| Status | Meaning |
| --- | --- |
| `200` | A JSON array of all registered versions for the identity, ordered by numeric major, minor and patch (an omitted patch is zero), from smallest to greatest. |
| `400` | An identity field is missing or invalid, a supplied version is invalid, or a query parameter is repeated or unknown. |
| `404` | No registered version matches the query. |

Each entry contains the registered rule fields, its stored canonical digest
(scheme 1 or 2), the original registering commit, the time the ledger first stored it and
the `owner`. The timestamp follows
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).
The owner is the authenticated sender stored from the first
registration of that version, as received. It is a repository identity for
GitHub OIDC or a key label for API keys. A repeat registration with the same
digest preserves the owner.

Each version's `rule_sets` array lists every registered Rule Set version
that contains the rule version, treating A.B as A.B.0 and including memberships
registered as disabled. Each entry contains the set's `source`, `path`, `id`, `version`
and display `name`, which falls back to the set ID when absent. Entries are
ordered by source, path and ID in ascending code point order, then by numeric
major, minor and patch version, treating an omitted patch as zero. A rule version with no matching Rule Set version
has an empty array.
A version registered under scheme 2 also carries its stored `definition`, its
`files` manifest and its `shared_files` manifest, each as an object. A version
registered under scheme 1 omits the three fields. The ledger returns the
definition and both manifests as stored. Consumers must treat them as
untrusted data and escape them for the display context.
Each version's `results` array lists, per execution point, how the rule
version ran in the repositories the viewer can see: `runs` counts its results,
`failures` the FAIL and ERROR ones among them, `last_failure_at` is the receipt
time of the newest failure and is omitted when there is none, and
`never_failed` is true when there are no failures. A result counts for the
version when it names the rule with either spelling of an equivalent version,
and for each distinct execution point of its attestation. Entries are ordered
by execution point in ascending code point order. A version without runs in
visible repositories has an empty array. Counts include results stored before
the aggregates were introduced once the ledger has completed their backfill
after start.

Reviews carry their effective `blocking` value and the registered prompt.
Optional fields are omitted when absent from the registration. The ledger
returns all texts and the knowledge document as stored. Consumers must treat
them as untrusted data and escape them for the display context.

The read changes nothing.

The `owner`, `rule_sets`, `definition`, `files`, `shared_files` and `results` fields are optional additions; consumers that ignore additional response fields remain compatible.
Consumers that ignore additional response fields can continue reading the
same version.
