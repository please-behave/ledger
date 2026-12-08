# Latest attestations

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [latest.schema.json](latest.schema.json) defines the structure of the response; the summary is defined in [attestation.schema.json](attestation.schema.json).

## Read

`GET /v1/attestations/latest` answers with `200` and a JSON array with one summary for every combination of repository, execution points and context that has an attestation with a commit. An attestation without a context forms its own combination, separate from every context value. The summary is that of the newest attestation with a commit in the combination, the one received last, and the one with the greater identifier when two were received at the same instant. The array is ordered by repository, execution points and context, the combination without a context first, and the order does not change while the stored data does not change. The array is empty when nothing matches. Besides the counts of results with status `WARN` and `NOT_RUN`, every summary carries `result_count`, the number of results the attestation holds, which is 0 for an attestation without results.

Only attestations of repositories the viewer can see ([visibility](viewer-access.md#visibility)) take part, so a combination of another repository is absent.

The read changes nothing.
