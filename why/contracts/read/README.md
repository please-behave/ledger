# Read API schemas

Each release of the ledger carries the JSON schemas of the read API (API-0002) as the asset `ledger-read-schemas.tar.gz`, so that consumers validate responses against the schemas of the ledger version they run against instead of keeping a copy. The same asset carries the contract documents, which state what a schema cannot express, such as ordering and the allowed query parameter values.

## Archive

- `manifest.json` names the API, its compatibility version and the schema file of each contract that has one: `{"api": "API-0002", "version": 11, "contracts": {"CON-0002": "read/latest.schema.json", ...}}`. Contracts that share a schema point to the same file.
- The schema files keep their paths below `why/contracts`, such as `read/latest.schema.json`. Schemas of other APIs that a schema references, such as `ingest/release-fact.schema.json`, are included, so every reference resolves inside the archive.
- The contract document of every contract in `api.yaml` and this file lie beside the schemas, such as `read/latest.md`. Their links to files outside the archive, such as `api.yaml` and the documents of the ingest API, resolve only in the repository at the released tag.
- The archive is reproducible: the same sources always give the same bytes.

## Compatibility

Within one API version, a release only adds optional fields and never removes, renames or narrows a field, in line with the expand and contract rule for the database. A consumer that pins a ledger release therefore validates the responses of that release and of every later release of the same API version. A breaking change raises the `version` in the manifest and in `api.yaml`.

The HTTP paths start with `/v1/`; the compatibility version is not part of them.
