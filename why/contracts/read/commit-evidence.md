# Commit evidence

The ledger serves reported evidence for an exact repository and commit.
The compatibility version is in [api.yaml](api.yaml), and the
[response schema](commit-evidence.schema.json) defines the response.

`GET /v1/repositories/commit-evidence` takes the required `repository` and
`commit` query parameters. URL-encode the repository identity and
supply the full 40- or 64-digit hexadecimal commit ID. The repository is
matched ignoring case and the commit as stored.

| Status | Meaning |
| --- | --- |
| `200` | The `evidence` field contains the selected attestation's metadata and Rule Set completeness, or is `null` when no attestation qualifies or the viewer cannot see the repository ([visibility](viewer-access.md#visibility)). |
| `400` | A parameter is missing, repeated or unknown, the commit ID is malformed, or the repository contains a NUL character. |

The ledger selects the newest attestation for the pair whose execution points
contain `check`, ordered by receipt time and then by greater attestation ID.
The evidence includes that attestation's `id`, `overall`, `received_at`,
`sender` and `auth_method`. The timestamp follows
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).
The method is `null` when the stored envelope did not carry it. Consumers can use the ID to
read the [attestation detail](attestation.md) and its reported rule results.

Only bindings at `check` in the selected attestation appear in `rule_sets`.
Repeated bindings of the same version count once, treating A.B as A.B.0.
The list is ordered by source, path, ID and numeric major, minor and patch
(an omitted patch is zero). Each set includes its registered display
name, falling back to its local ID. Registration, completeness and
`non_passing_members`, including the `verification` reason of an unverified
`PASS`, follow the [repository compliance contract](rule-set-compliance.md),
evaluated on each read with the registrations current then, also for an
older commit.
An attestation with no bindings at `check` has an empty `rule_sets` list.

The read changes no stored data. Consumers must escape stored text for display
and present the result as evidence reported by the sender.
