# Push records of a commit

`GET /v1/commits/pushes` takes the required `repository` and `commit` query
parameters with the parameter rules, matching and
[visibility](viewer-access.md#visibility) of the
[commit detail](commit-detail.md).

| Status | Meaning |
| --- | --- |
| `200` | An array of the up to 3 newest [push records](../ingest/push.md) whose outgoing commits contain the commit, newest first by receipt time and then storage order. An unknown repository or commit, or a repository the viewer cannot see, returns an empty array. |
| `400` | A parameter is missing, repeated or unknown, the repository is empty or contains a NUL character, or the commit ID is malformed. |

Each record has:

- `received_at`, its receipt time, and the authenticated `sender`.
- `truncated`, whether the outgoing range had more commits than the record
  carries. It is `null` for records stored before the ledger kept the flag,
  because their truncation is unknown.
- `pre_push`, the `id`, `execution_points` and `overall` of the newest
  attestation with the record's run ID, repository and sender, or `null` when
  the record names no run or none is stored.
- `ref_updates`, in record order, each with `ref`, `old` (`null` for a created
  reference), `new` and `check`. `check` holds the `id` and `overall` of the
  newest attestation of the repository whose reported commit is `new` and
  whose execution points contain `check`, or `null`.
- `commits`, in push order, each with `commit` and `runs`. `runs` lists, for
  each execution point in ascending order, the `count` of attestations that
  resolve to this commit through a link of this record and how many of them
  did `not_passed`, meaning their `overall` is not `PASS`. An attestation
  resolves through its newest matching link, as in
  [attestation detail](attestation.md), so a run linked again by a later
  record no longer counts for its earlier commit. An attestation with several
  execution points counts once for each.

A record states which commits a pre-push run sent out, not that the remote
accepted them ([push contract](../ingest/push.md)). The read changes nothing. The
[response schema](commit-pushes.schema.json) defines the response, and
[api.yaml](api.yaml) declares the compatibility version.
