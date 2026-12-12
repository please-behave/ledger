# Newest attestations by execution point and context

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [newest-by-point.schema.json](newest-by-point.schema.json) defines the structure of the response; the summary is defined in [attestation.schema.json](attestation.schema.json).

## Read

`GET /v1/attestations/newest-by-point?repository=<identity>` answers with `200` and a JSON array with one entry for every combination of execution point and context that the attestations of the repository report. The `repository` parameter is required: a URL-encoded normalized repository identity, for example `github.com%2Fowner%2Frepository`. The answer is `400` when it is missing, empty, contains a NUL character or is repeated, and for any other parameter.

An attestation with several execution points counts for each of them. An attestation without an execution point forms its own group, and an attestation without a context forms its own combination, separate from every context value. Attestations with and without a commit take part, so a run that reports no commit, such as a pre-commit run, is returned when it is the newest of its combination.

An entry is the summary of the newest attestation in the combination, the one received last, and the one with the greater identifier when two were received at the same instant. It carries the fields of the [latest attestations](latest.md) read, `commit` only when the attestation has one, and `execution_point`, the point of the combination, absent for the group without an execution point. `execution_points` still lists all points of the attestation.

The array is ordered by execution point and then context, the group without an execution point and the combination without a context first, and the order does not change while the stored data does not change. The read has no paging and no limit: the array holds one entry per execution point and context the repository reports. It is empty when nothing matches.

Only attestations of repositories the viewer can see ([visibility](viewer-access.md#visibility)) take part. A repository the viewer cannot see answers like a repository without attestations.

The read changes nothing.
