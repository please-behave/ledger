# Registered Rule Set versions

The ledger serves this read to the cockpit. The compatibility version is in
[api.yaml](api.yaml). The [response schema](rule-set.schema.json) defines the
version history.

`GET /v1/rule-sets/detail` takes the required `source`, `path` and `id`
query parameters. URL-encode them as for [registered rules](rule.md).
The identity follows the [Rule Set registration contract](../ingest/rule-set-registration.md).

An optional `version` query parameter restricts the array to the matching
version, treating A.B and A.B.0 as equivalent. The response preserves the
stored version spelling.

| Status | Meaning |
| --- | --- |
| `200` | A JSON array of every registered version, ordered by numeric major, minor and patch (an omitted patch is zero), from smallest to greatest. |
| `400` | An identity field is missing or invalid, a supplied version is invalid, or a query parameter is repeated or unknown. |
| `404` | No registered version matches the query. |

Each entry contains the identity, version, stored name, description and
knowledge document, and the full member list in registration order. Each
member carries the rule identity, version, digest and enabled state, and
the `execution_points` and `file_change_triggers` it was registered with.
Member digests are returned as stored, with scheme 1 or 2.
Optional fields are omitted when absent; absent member fields are unknown. The entry includes the set
`digest` (scheme 1 or 2), original registering `commit` and `registered_at` time. The
timestamp follows
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).

The ledger returns texts as stored and leaves registrations unchanged.
Consumers must treat the texts as untrusted and escape them for display.
