# Policy registration

The trusted gateway sends `POST /v1/policy-registrations` with `sender` (the
authenticated repository), `ref` (the verified full Git branch ref
`refs/heads/…`) and a nonempty `policies` array. The
[request schema](policy-registration.schema.json) defines the body. The ledger
rejects invalid Git branch refs, duplicate JSON object keys at any depth and
bodies over 2 MiB. It validates the whole batch before writing any entry. Every
entry carries `source`, which must equal `sender`, the relative directory
`path` (`.` for the root), `commit`, optionally `version` and the complete parsed
[policy document](policy-document.md). The entry and the document both carry a
version that identifies the same numeric version, or neither does. The version
has no effect on what applies (why:DEC-0065).

A policy source is the repository, directory and full ref, and its current
state is the one registered last (why:DEC-0065). The repository is the one
that the name in `source` [leads to](../README.md#names-of-repositories), so
that the states registered before and after a rename are one history, and a
repository that takes the name of an earlier one starts without policies
(why:DEC-0081). Registrations of one source are applied one after another. A
successful request returns HTTP 200 and a
[receipt](policy-registration-receipt.schema.json) with one outcome in request
order. Each outcome contains the submitted document's computed digest.
`unchanged` means that the current state has the same digest; nothing is
stored, so the current state keeps its commit and registration time. `created`
appends a new current state, also when its content or commit was registered
before. The ledger stores the classes, assignments, stages and waivers of a
created state as rows in the same transaction, so that policies can be
evaluated without parsing the document. Invalid batches return HTTP 400, or
413 for a body above the byte limit.

The operator can override these defaults with positive whole numbers. The
body limit still applies.

| Setting | Default | Scope |
|---|---:|---|
| `LEDGER_POLICY_MAX_POLICIES` | 100 | Policies per batch |
| `LEDGER_POLICY_MAX_CLASSES` | 100 | Classes per document |
| `LEDGER_POLICY_MAX_ASSIGNMENTS` | 100 | Assignments per document |
| `LEDGER_POLICY_MAX_STAGES` | 256 | Total stages across a document |
| `LEDGER_POLICY_MAX_REPOSITORIES` | 256 | Repositories per explicit list |
| `LEDGER_POLICY_MAX_WAIVERS` | 256 | Waivers per document |
