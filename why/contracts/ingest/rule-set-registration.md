# Rule Set registration

The gateway sends the authenticated sender, commit and sets to
`POST /v1/rule-set-registrations`. The [request schema](rule-set-registration.schema.json)
defines the JSON body. The body limit is 2 MiB (2,097,152 bytes), including the
envelope. Limits on text lengths count Unicode characters. Each source starts
with a Git host without a port. The ledger rejects duplicate JSON keys at every
level and validates the entire batch before storing any registrations.

A Rule Set version is keyed by source, directory path, ID and version
(why:DEC-0016). Rule Set and member versions use A.B or A.B.C under
why:DEC-0039. The ledger treats A.B and A.B.0 as the same version and keeps
the first registered spelling. It verifies every member, including disabled
members, using its source, directory path, ID and version to find the
registered rule digest. A member whose registered version has only a scheme 1
digest, like one without any registration, fails as `unregistered`. Members can
come from any source. The request accepts only the scheme 2 shape under
why:DEC-0041 and why:DEC-0042: every set carries its parsed `definition` and
every member digest has the form `v2:sha256:` followed by 64 lowercase
hexadecimal digits. A request in the earlier shape returns `400`. The ledger
stores the original membership, the definition, the optional name, description
and knowledge document, and the sender, commit and registration time for the
first successful registration. Registered text is untrusted data and is
preserved as received, including line endings.

The `definition` is the complete parsed `ruleset.toml` as an object, including
the fields the ledger does not know, without its `version`, which the set
carries separately. It accepts the values of the rule definition in the
[rule registration](rule-registration.md): up to 256 properties with keys of at
most 256 characters per object, up to 1,024 array entries, strings of at most
65,536 characters, booleans and signed 64-bit integers.

The digest is computed by the ledger and returned in every outcome. It follows
the canonical form of the [rule digest](../rule-digest/digest.md) for scheme 2,
with the prefix `v2:sha256:`, over an object with these members:

| Member | Value |
|---|---|
| `name` | The display name, when submitted. |
| `description` | The description, when submitted. |
| `knowledge` | The complete knowledge document as an object, when submitted. |
| `definition` | The parsed set definition. |
| `members` | The members in submitted order, each an object with `source`, `path`, `id`, `version`, `digest`, `enabled` and, when submitted, `execution_points` and `file_change_triggers`. |

Absent optional members are omitted. The key, the sender and the commit are
outside the digest, and so is the set's own version. A repeat registration
under the same key therefore compares equal if and only if everything the
digest covers is equal. The [set vectors](../rule-digest/set-vectors-v2.json)
are normative.

A member may carry `execution_points`, a list of 1 to 64 distinct
execution point names of 1 to 128 characters without NUL, like the bindings of an
attestation, and `file_change_triggers`, a boolean. They
state the execution points the member runs at, its own or else those of its
Rule Set, and whether it declares file-change triggers. Both are optional and
independent. The ledger stores them with the membership of the first
registration and they enter the digest (DEC-0007). A repeated registration of a version that carries other values is a
`conflict`. The ledger never updates or completes them afterwards.

A valid batch returns `200 OK` with an `outcomes` array in request order.

| Outcome | Meaning |
|---|---|
| `created` | The key was new and the ledger stored the set version. |
| `unchanged` | The key already held the submitted digest. The original registration is preserved. |
| `conflict` | The key held a different digest. The original registration is preserved. |
| `invalid_members` | Member verification failed. The ledger stores nothing for this set and lists all failures. |

The first three outcomes carry the computed `digest`. The
`invalid_members` outcome instead carries a nonempty `failures` array in member
order. Each entry has a distinct zero-based `member_index` and a `reason` of
`unregistered` or `digest_mismatch`.

Each outcome affects only its set. Repetitions within the batch are evaluated
in request order. An invalid request returns `400`, and a body above the limit
returns `413`. An unexpected storage failure returns `500`. Completed
registrations may already be stored and can be retried safely.
