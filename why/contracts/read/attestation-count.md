# Attestation count

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [attestation-count.schema.json](attestation-count.schema.json) defines the response.

## Read

`GET /v1/attestations/count` answers with `200` and `{"total": <number>}`: the number of attestations that all pages of the [attestation history](history.md) return for the same parameters.

It takes the parameters of the history read with their meaning, bounds and `400` cases, except `limit` and `before`, which answer `400`. `from` and `to` are required; without them the answer is `400`.

Only attestations of repositories the viewer can see ([visibility](viewer-access.md#visibility)) count, so a filter naming a repository or owner the viewer cannot see answers `0`, as for an unknown one.

The read changes nothing.
