# Where a rule runs

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [rule-usage.schema.json](rule-usage.schema.json) defines
the response.

`GET /v1/rules/usage` states which versions of one rule the repositories the
viewer can see ([visibility](viewer-access.md#visibility)) run today. It takes
these query parameters:

| Parameter | Required | Meaning |
| --- | --- | --- |
| `rule_source`, `rule_path`, `rule_id` | yes | The rule identity. |
| `rule_version` | no | Only results of this version of the rule, with A.B equal to A.B.0. |

The parameters have the names, bounds and formats of those of
[where a rule failed](rule-failures.md): `rule_source`, `rule_path` and
`rule_version` are empty for a result without rule metadata, and `rule_id` is
not empty. A missing, repeated, unknown or invalid parameter returns `400`.

The ledger considers the newest attestation containing `check` of each visible
repository that is neither archived nor deleted, selected as in the
[Rule Set compliance read](rule-set-compliance.md). `entries` holds one entry
per repository and version of the rule in that attestation, with A.B equal to
A.B.0: its `repository`, the `version`, empty for a result without one, the
`status`, the `verification` as on the
[attestation read](attestation.md#result-verification), the identifier of the
`attestation` and its `received_at`. Several results of one version count once,
with the worst status in the order `ERROR`, `FAIL`, `WARN`, `NOT_RUN`, `PASS`;
among those of that status an unverified result counts before a verified one,
and `mismatch` before `unregistered`. A version that is reported both as A.B
and as A.B.0 is spelled A.B.

`first_run_at` is the receipt time of the first result of the rule in the
repository, in any version and at any execution point, and
`version_first_run_at` that of the first result of this version, with A.B equal
to A.B.0. A result counts whatever its status
([REQ-0125](../../requirements/REQ-0125.yaml)). Each is `null` when the ledger
keeps none yet. The fields are optional in the schema, so adding them keeps the
compatibility version.

Entries are ordered by version ascending, compared numerically with the empty
version first, then by repository in code point order. At most the first 500
are listed; `total` states how many there are, and `versions` the number of
repositories per version over all of them, ordered by version ascending.

An unknown rule returns `200` with empty `entries`. A repository the viewer
cannot see counts nowhere. Timestamps follow
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).

The read changes no stored data.
