# Release fact

The gateway sends one JSON object to the ledger at `POST /v1/facts/releases`.
The [request schema](release-fact.schema.json) defines the body. The body limit
is 2 MiB (2,097,152 bytes). The ledger rejects duplicate keys.

The repository uses the same platform-neutral Git identity as attestations.
Release facts use 1 to 256 Unicode characters without NUL for the repository
and version.
The version is an opaque string and is compared exactly, including whitespace
and case. A release may have any version label, with or without a Git tag.
The commit is the full Git object ID supplied in the request. The ledger
preserves its spelling and compares hexadecimal digits case-insensitively.

The gateway authenticates the sender before forwarding the request and forwards
release facts only with GitHub OIDC (why:DEC-0062). For `github_oidc`, the
sender is the normalized, lowercase GitHub repository identity and must match
the reported repository, ignoring case. The ledger also accepts `api_key`, with
a key label as the sender that it does not compare with the repository.

The ledger stores the first fact per repository and version with its sender,
authentication method and ledger receipt time. Receipt time describes when
the ledger recorded the fact. Recording a release fact requires no attestation
and creates no evidence.

| Status | JSON body | Meaning |
| --- | --- | --- |
| `201 Created` | `{"outcome":"created"}` | The ledger stored the new release fact. |
| `200 OK` | `{"outcome":"unchanged"}` | The same repository and version already reference the same commit. The first record is preserved. |
| `409 Conflict` | `{"outcome":"conflict"}` | The same repository and version already reference a different commit. The first record is preserved. |

Invalid submissions return `400`. Requests above the body limit return
`413`. Unexpected storage failures return `500`.
