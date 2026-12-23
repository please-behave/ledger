# Attestation envelope

Producer: the gateway. Consumer: the ledger. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [attestation.schema.json](attestation.schema.json) defines the structure of the envelope. The gateway authenticates the sender and validates the public attestation. The ledger parses the envelope and validates any rule metadata and bound Rule Sets against this contract.

## Ingest

`POST /v1/attestations` carries one envelope as a JSON body.

| Status | Meaning |
| --- | --- |
| `201` | The attestation, its bound Rule Sets and all of its results are stored. The body is a JSON object with the attestation's `id`. |
| `400` | The body is not a valid envelope, contains an unknown field or violates a database constraint. Nothing is stored. |

Any other failure to store is answered with `500` and stores nothing.
When a database constraint causes a `400`, the ledger logs the constraint
name at debug level when PostgreSQL supplies it.

The `repository` identity has 1 to 2,048 Unicode characters without NUL and
must fit the same limit after lowercasing.

The gateway may include `auth_method` alongside `sender`, with the value
`api_key` or `github_oidc` from its authentication of the sender. The stored
envelope preserves the field when supplied. Omitting it leaves the
authentication method unknown.

The gateway may also include `ci_run_url`, the address of the CI run that
produced the attestation. It is an absolute `https` address with a host, of 1
to 2,048 characters without whitespace or control characters; any other value
is refused with `400`. It belongs to the envelope, never to the `attestation`
the client sent. The ledger stores it with the attestation, and omitting it
leaves the address unknown. Attestations are never updated, so an attestation
stored without an address never gains one.

## Commit, agent and context

An attestation whose execution points include `check` requires a `commit`.
For other execution points the sender may omit it. A supplied commit is a
40- or 64-character hexadecimal string. The sender may include `agent` as
an opaque, self-reported string of 1 to 256 Unicode characters without NUL.
The sender may also include `context`, an opaque, self-reported string of 1 to
128 Unicode characters without NUL that names what differs between runs of one
execution point at one commit (why:DEC-0034). It applies to every execution
point and sender. The ledger stores the commit, agent and context as supplied
and uses SQL null for an omitted value. Commit evidence, repository status and Rule Set completeness use
attestations containing `check` (why:DEC-0029).

The optional `run_id` is the self-reported UUID of a Git-hook run, in hyphenated
hexadecimal form (why:DEC-0068). The row stores the UUID, or SQL null when
omitted. The envelope retains the original representation. A separate
[commit link](commit-link.md) or [push record](push.md) can later associate the
run with a commit (why:DEC-0068).

## Rule metadata

A result identifies the rule within the run by its top-level `id`, a string
of 1 to 512 Unicode characters without NUL.
It may also include a `rule` object carrying the stable identity defined in
why:DEC-0010. The object requires `source` (normalized Git repository
identity), `path` (repository-relative rule directory) and `id` (rule ID
within that source). The schema limits their lengths.

An object with versioned metadata carries both `version` and `digest`.
The version uses the owner-assigned A.B or A.B.C format in why:DEC-0039 and the length
limit in the CLI's [rule definition](https://github.com/please-behave/cli/blob/main/why/contracts/configuration/rule.md).
The digest is a bounded, non-empty string. An identity alone omits both keys.

## Result duration

A result may include `duration_ms`, the elapsed execution time of the rule in
milliseconds: an integer from 0 to 86,400,000. Omitting it means the duration
is unknown, and an attestation without it stays valid. A value outside the
bounds, a non-integer or a null is a `400`.

## Bound Rule Sets

An attestation may include a `rule_sets` array of up to 100 bindings
(why:DEC-0018). Each entry requires `source`, `path`, `id`, `version` and
`execution_points`. The source is a normalized Git repository identity
with a host and no port. The path is a repository-relative directory,
with `.` for the repository root. Source and path are each limited to
256 characters. The ID contains 1 to 128 ASCII letters, digits, underscores
or hyphens. The version uses the same syntax and limit as rule metadata.
Each binding lists 1 to 64 execution points, each a non-empty string of up
to 128 characters without NUL characters.

## Storage

The attestation and its results are appended in one transaction. The position of a result in `results` is kept. The envelope is stored as received. Its `id` is a version 7 UUID that the ledger generates on receipt. Identifiers of later attestations are greater than those of earlier ones.

The result row stores any supplied rule metadata alongside the run-scoped ID.
Omitted metadata leaves the corresponding columns null. A supplied `duration_ms` is
stored in the result's `duration_ms` column, and an omitted one leaves it null.

The attestation row stores the supplied binding list in array order, including
all reported execution points and any unregistered versions. An omitted list
is stored as an empty list. The stored envelope retains whether the list
was supplied.

The ledger does not authenticate, does not detect repeated deliveries and does not read attestations through this API.
