# Commit link

The gateway sends an authenticated association to the ledger at
`POST /v1/commit-links` using [the commit link schema](commit-link.schema.json).
It supplies the normalized repository and authenticated sender label alongside
the full Git object ID and 1 to 100 run IDs. Run IDs use the UUID syntax of the
[attestation envelope](attestation.md).
The repository has 1 to 2,048 Unicode characters without NUL and must fit
the same limit after lowercasing. The sender label is non-empty and contains
no NUL characters. The gateway may add `received_at` and `delivery_id`
([delivery](attestation.md#delivery)); the ledger checks them, and they have no
further effect on a commit link.

| Status | Meaning |
| --- | --- |
| `201` | All links were appended. The body is empty. |
| `400` | The message is invalid. No link is stored. |
| `500` | The batch could not be stored. No link is stored. |

The ledger appends one row per supplied run ID in a single statement. Repeated
reports are retained and a link may be stored before its attestation. Links of
[push records](push.md) are stored alongside and resolve runs on the same terms
(why:DEC-0068). The [read contract](../read/attestation.md) defines resolution.
