# Rule Set compliance by repository

The ledger serves this read to the cockpit. The compatibility version is in
[api.yaml](api.yaml). The [response schema](rule-set-compliance.schema.json)
defines the entries.

`GET /v1/rule-sets/compliance` takes the required `source`, `path` and `id`
query parameters. URL-encode them as for [registered rules](rule.md).

An optional `version` query parameter restricts the results to matching
bindings, treating A.B and A.B.0 as equivalent.

| Status | Meaning |
| --- | --- |
| `200` | A JSON array with an entry for each repository and bound version, ordered by repository and numeric major, minor and patch (an omitted patch is zero). An identity with no current bindings returns an empty array. |
| `400` | An identity field is missing or invalid, a supplied version is invalid, or a query parameter is repeated or unknown. |

The ledger selects the newest attestation containing the `check` execution
point for each repository by receipt time, then by greater attestation ID
when receipt times tie. Only bindings whose execution points contain `check`
in that attestation appear in the response. Repeated bindings of the same
version count once, treating A.B and A.B.0 as equivalent. The response uses
the spelling from the first check binding for that version.

A registered bound version is complete when every member that counts has a
matching `PASS` result, every matching `PASS` result is verified and no
matching result has another status, apart from the members with file-change
triggers described below
([why:DEC-0073](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0073.yaml)).
The ledger matches results by rule source, path and local ID, and verifies each
result as the [attestation read](attestation.md#result-verification) does, with
the registrations current at the time the completeness is computed.
`non_passing_members` contains the registered identity and version of each
member that counts with a distinct non-`PASS` status or an unverified `PASS`,
in member order, then by status and then by reason. It never contains a
member that counts as satisfied. An entry for an
unverified `PASS` has the status `PASS` and a `verification` field with the
reason, `unregistered` or `mismatch`; entries for other statuses have no
`verification` field. A missing result is reported as `NOT_RUN`.

A member that the bound version registers as disabled does not count, whatever
result is reported for it, and `non_passing_members` never names it
([why:DEC-0074](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0074.yaml)).
A registered version without an enabled member is complete once it is bound.
An enabled member counts only if its registered `execution_points` contain
`check`, as [why:DEC-0073](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0073.yaml)
decides. A member registered with `file_change_triggers` counts as satisfied
without a matching result and with the status `NOT_RUN`: a rule that nothing
triggered counts as passed. The [attestation read](attestation.md) still
states the `NOT_RUN`. `NOT_RUN` of a member without triggers, `WARN`, `FAIL`
and `ERROR` stay non-passing. An enabled member of a
version registered without these fields counts and needs `PASS`. The
[completed Rule Sets read](completed-rule-sets.md) and the commit evidence
apply the same rule.

`first_seen_at` is the receipt time of the first check attestation with which
the repository bound this version for `check`
([REQ-0129](../../requirements/REQ-0129.yaml)), with A.B and A.B.0 as one
version, so that a reader sees since when the repository uses it. A repository
that left the version and came back keeps the first time. It is `null` when the
ledger keeps none yet. The field is optional in the schema, so adding it keeps
the compatibility version.

An unregistered bound version has `registered: false`, `complete: false` and
an empty `non_passing_members` list. The response omits repositories the viewer cannot see
([visibility](viewer-access.md#visibility)).
The ledger keeps the completeness when it stores a check attestation and
recomputes it when a Rule Set or rule registration changes it, so the read
reflects current registrations. It changes no stored data.
