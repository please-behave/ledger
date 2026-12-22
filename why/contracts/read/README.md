# Read API schemas

Each release of the ledger carries the JSON schemas of the read API (API-0002) as the asset `ledger-read-schemas.tar.gz`, so that consumers validate responses against the schemas of the ledger version they run against instead of keeping a copy. The same asset carries the contract documents, which state what a schema cannot express, such as ordering and the allowed query parameter values.

## Archive

- `manifest.json` names the API, its compatibility version and the schema file of each contract that has one: `{"api": "API-0002", "version": 11, "contracts": {"CON-0002": "read/latest.schema.json", ...}}`. Contracts that share a schema point to the same file.
- The schema files keep their paths below `why/contracts`, such as `read/latest.schema.json`. Schemas of other APIs that a schema references, such as `ingest/release-fact.schema.json`, are included, so every reference resolves inside the archive.
- The contract document of every contract in `api.yaml` and this file lie beside the schemas, such as `read/latest.md`. Their links to files outside the archive, such as `api.yaml` and the documents of the ingest API, resolve only in the repository at the released tag.
- The archive is reproducible: the same sources always give the same bytes.

## Compatibility

Within one API version, a release only adds optional fields and never removes, renames or narrows a field, in line with the expand and contract rule for the database. A consumer that pins a ledger release therefore validates the responses of that release and of every later release of the same API version. A breaking change raises the `version` in the manifest and in `api.yaml`.

Version 2 allows history and detail responses to omit `commit` for
attestations that report none. Consumers must use the version 2 schemas to
validate those responses. The HTTP paths still start with `/v1/`.

Version 3 adds required monitoring fields to every repository overview
entry. Consumers that validate the overview must use the version 3 schema.

Version 4 adds the required `archived` field to every repository overview
entry. Consumers that validate the overview must use the version 4 schema.

Version 5 adds the required `archived` field to every registered rule and Rule Set entry. Consumers that validate these reads must use the version 5 schemas.

Version 7 requires the `X-Viewer-Id` header on every read and adds the viewer access read. Consumers must name the viewer to read at all.

Version 8 adds the required `viewer_administers` field to every repository overview entry. Consumers that validate the overview must use the version 8 schema.

Version 9 adds the outcome `waived` to the repository policy, the policy summary of the overview and the policy compliance summary, and the required `waiver` field to every Rule Set of the repository policy. Consumers that validate these reads must use the version 9 schemas.

Version 10 names every policy state by the required `registration`, `commit` and `registered_at` beside its `version`, which can be `null`, and replaces `highest_version` of the policy registration history with `current`. Consumers that read policies must use the version 10 schemas.

Version 11 reads one policy state by its `registration` alone and no longer by `version`. Consumers must take the identifier from a read that names the state.
