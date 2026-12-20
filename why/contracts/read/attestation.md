# Attestation

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [attestation.schema.json](attestation.schema.json) defines the structure of the response.

## Read

`GET /v1/attestations/{id}` carries the attestation's identifier in the path.

| Status | Meaning |
| --- | --- |
| `200` | The body contains the attestation's summary fields, its `rule_sets` bindings and its `results` in reported order. Its `result_count` equals the length of `results`. |
| `400` | The identifier is not a UUID. |
| `404` | No attestation of a repository the viewer can see ([visibility](viewer-access.md#visibility)) has the identifier. The answer is the same for an attestation of another repository. |

The read changes nothing.

The summary's `received_at` is when the ledger received the attestation.
It follows [why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).

The latest, history and detail reads and the commit detail include the stored
`commit`, `agent` and `context` when present and omit each absent field. The
`agent` and `context` are opaque, self-reported strings. Consumers must escape
them when displaying them. The ledger gives the `context` no meaning: evidence,
status, Rule Set completeness, release lists and the repository overview ignore
it and use only attestations containing `check` (why:DEC-0034).

History, detail and the commit detail also include `auth_method`, the method
by which the gateway authenticated the sender (`api_key` or `github_oidc`, the
values of the release and deployment reads), as stored with the
[attestation](../ingest/attestation.md). It is `null` when the stored
attestation carries none: `null` means "not recorded", never "not
authenticated".

The detail also includes `ci_run_url`, the address of the CI run stored with
the [attestation envelope](../ingest/attestation.md), or `null` when none was
stored.

History and detail also include `linked_commit` when a stored link matches the
attestation's run ID, repository and sender label, whether it came from a
[commit link](../ingest/commit-link.md) or a [push record](../ingest/push.md).
The newest matching link by storage order wins, whether it arrived before or
after the attestation, so a commit rewritten and pushed again replaces the
earlier link. The field is omitted when no link matches. The reported `commit`
remains independent, and commit links carry no evidence (why:DEC-0047).

## Bound Rule Sets

The `rule_sets` array contains the stored bindings in reported order, including
bindings for unregistered versions. Each binding contains its `source`, `path`,
`id` (the Rule Set's local ID), `version` and `execution_points` as reported.
The array is empty when no bindings were stored.

The ledger includes `description` when the registration matching the binding's
`source`, `path`, `id` and `version` has a description. It omits the field
when that registration or its description is absent. The ledger returns the
full text as stored. The consumer must escape this untrusted text when displaying it.

## Stored rule identity

When a result has a stored identity, the ledger returns it in `rule` with
`source`, `path` and `id` (the rule's local ID). The result's top-level `id`
is the run-scoped rule ID. The ledger includes `rule.version` when stored and
omits the digest. It omits `rule` when no identity was reported. The ledger
returns the values as stored, and the consumer must escape them when using
them in links or displaying them.

## Result verification

Every result has a `verification` object. The ledger looks up the stored rule source, path, local ID and version in the registry and compares the reported digest with the registered digest.

| Verification object | Meaning |
| --- | --- |
| `{"status":"verified"}` | The registration matches the identity and version, and the digests are equal. |
| `{"status":"unverified","reason":"mismatch"}` | The registration matches the identity and version and has the digest scheme of the result, and the digests differ. |
| `{"status":"unverified","reason":"unregistered"}` | The result lacks an identity, version or digest, or there is no registration for that identity and version in the digest scheme of the result. |

The digest scheme is the prefix before the first colon of a digest. A
registration whose scheme differs from that of the result's digest does not
count: the result is `unregistered`, never `mismatch`
([why:DEC-0042](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0042.yaml)).

The ledger computes verification on each read. A later registration can resolve an earlier result while the attestation and its results stay as reported.

## Registered rule name and description

A result includes `name` and `description` when the registration matching its
stored rule source, path, local ID and version has those values. The ledger
returns each value in full as stored, regardless of the digest comparison.
It omits both fields when there is no matching registration and omits each
field whose value is absent from the registration. The consumer must escape
this untrusted text when displaying it.
