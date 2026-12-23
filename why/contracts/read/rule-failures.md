# Where a rule failed

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml). [rule-failures.schema.json](rule-failures.schema.json)
defines the response.

`GET /v1/rules/failures` lists the repositories the viewer can see
([visibility](viewer-access.md#visibility)) in which one rule failed within a
period. It takes these query parameters:

| Parameter | Required | Meaning |
| --- | --- | --- |
| `rule_source`, `rule_path`, `rule_id` | yes | The rule identity. |
| `rule_version` | no | Only results of this version of the rule. |
| `execution_point` | no | Only results of attestations at this execution point. |
| `from`, `to` | yes | The first and the last day of the period. |

The rule parameters have the names, bounds and formats of the series of one
rule in the [rule effectiveness report](rule-effectiveness-report.md#series-of-one-rule):
`rule_source`, `rule_path` and `rule_version` are empty for a result without
rule metadata, and `rule_id` and `execution_point` are not empty. The period
follows the shared rules of
[scope and period](compliance-report.md#scope-and-period):
at most 400 days and not after today. A missing, repeated, unknown or invalid
parameter returns `400`.

Runs and failures count as in the rule effectiveness report for the scope of
every visible repository: by the day on which the ledger received each
result, once for each execution point of its attestation, and a failure is a
`FAIL` or `ERROR` result. Without `rule_version`, every version counts; without
`execution_point`, every execution point.

`entries` holds one entry per visible repository in which the rule had at
least one failure within the period: its `repository`, `runs`, `failures`, the
`errors` among them, `last_failure_at`, the receipt time of the newest
attestation in the period with a failing result of the rule, and the
identifiers of attestations received in the period whose result of the rule
was a failure. `failed_attestation` is the newest with a `FAIL` result, or
`null` when there is none; `errored_attestation` is then the newest with an
`ERROR` result, and `null` whenever there is a `FAIL`. When the period
holds no such attestation, because its failures were counted before a
[change of the time zone](viewer-access.md#time-zone), the three fields name the
newest one received at most 26 hours outside it. Newest means by receipt
time, then by identifier, descending. Entries are ranked by `failures`, then by
`last_failure_at`, both descending, then by repository in code point order.
At most the first 100 are listed; `total` states how many there are, and
`repositories` the number of visible repositories in which the rule ran within
the period. When `total` is at most 100, the failures of the entries sum to
the failures that the rule effectiveness report states for the same rule,
period and scope of every visible repository.

An unknown rule and a rule that never failed within the period return `200`
with empty `entries`. A repository the viewer cannot see counts nowhere.
Timestamps follow
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).

The read changes no stored data.
