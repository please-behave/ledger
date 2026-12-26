# API contracts

An API is a compatibility boundary between a producer and its consumers. A contract defines one part of that boundary; contracts in the same API share one compatibility version.

The APIs and their contracts are listed in their indexes: [Ingest](ingest/api.yaml), [Read](read/api.yaml) and [Rule Digest](rule-digest/api.yaml).

## Representation

Each API directory contains an `api.yaml`, validated by the [contract index schema](https://github.com/why-first/why/blob/main/spec/contract-index.schema.json) of the Why specification. The index records the stable `API-NNNN` ID, the name, the compatibility version and the contracts. Each contract records a globally unique, stable `CON-NNNN` ID, a name, a Markdown document, an optional structural JSON schema and the requirements it specifies. IDs are never reused. Document and schema paths are relative to the index, stay inside the directory and are not reached through symbolic links.

## Repository identities

A repository identity, and its host, owner or name where a contract carries
them apart, is compared case-insensitively in every contract (DEC-0011). The
ledger stores and returns the lowercase form, and an exact comparison in a
contract compares lowercase forms. Documents the ledger keeps as received,
such as an attestation envelope or a policy document, keep the case in which
they were submitted.

## Names of repositories

The ledger tells repositories apart by an internal identity (why:DEC-0081), and
`host/owner/name` is a name of a repository. A name leads to the repository that
holds it, or to the one that held it last when no other repository took it
since. This holds for a fact on receipt, for a parameter that names a repository
and for a list in a policy or waiver. A `repository` in a response is the current
name, also when the fact arrived under a former one. Only a document returned as
received carries the name it arrived with.

The `source` of a policy is a name of the repository it belongs to. A viewer who
can [see that repository](read/viewer-access.md#visibility) reads its current
name and finds the policy by every name that leads to it. Any other viewer reads
the name that the owner in question bound the policy under and finds it by that
name alone, also when another repository has taken it. For them every other name
is one that the ledger does not know, so that they do not learn of a rename
([REQ-0192](../requirements/REQ-0192.yaml)). Where a response is ordered by
source, it is ordered by the names it shows.

## Settings

[`settings.json`](settings.json) lists every environment variable of the ledger for the operation guide of the platform repository ([REQ-0184](../requirements/REQ-0184.yaml)). It belongs to no API. `format` is the version of its structure. Each setting has a `name`, `required`, `default` (null without one) and `secret`, which marks a value that belongs in a secret store. A setting that is needed only together with another one is not `required`. The meanings are in the [README](../../README.md#running).

## Authority

Requirements state the product promises; contracts define their exact interfaces. A structural schema defines fields, types and representable constraints. Its Markdown document defines meaning, sequencing, errors and conditions that need validation beyond the schema. Do not repeat field tables or bounds in both places.

Contracts and requirements must agree. Resolve contradictions with the owner; existing code never silently changes a contract.
