# Push record

At `pre-push` the CLI sends one push record through the gateway, which
forwards it to the ledger at `POST /v1/pushes` using
[the push record schema](push.schema.json) (why:DEC-0068). The record carries:

- `repository`, an identity of 1 to 2,048 Unicode characters without NUL that
  must fit the same limit after lowercasing, and `sender`, the authenticated
  sender label (non-empty and without NUL);
- an optional `run_id`, the ID of the pre-push run;
- `ref_updates`, 1 to 20 updated references in the order of the push, each
  with its name `ref` (not empty, without NUL characters), its `old` object ID,
  null for a created reference, and its `new` object ID;
- `commits`, the 1 to 100 outgoing commits in push order, each with its full
  object ID `commit` and the `run_ids` of the 0 to 100 Git-hook runs assigned
  to it, at most 1,000 run IDs in the record;
- `truncated`, true when the outgoing range had more commits than the record
  carries;
- the optional `received_at` and `delivery_id` of the gateway
  ([delivery](attestation.md#delivery)).

Object IDs and run IDs use the syntax of the [commit link](commit-link.md).

| Status | Meaning |
| --- | --- |
| `201` | The record was appended. The body is empty. |
| `200` | The record was stored before under its `delivery_id`. Nothing changes, and the body is empty. |
| `400` | The message is invalid. Nothing is stored. |
| `500` | The record could not be stored. Nothing is stored. |

The ledger appends the push, its reference updates and its commits in their
order, and one commit link per commit and run ID that references the push, all
in one transaction, and stores `truncated` with the push. A run may be
linked by several records and by [commit links](commit-link.md); the
[read contract](../read/attestation.md) defines which link resolves it. A record states which commits a pre-push run sent out,
not that the remote accepted them.
