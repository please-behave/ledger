# Policy registration

The trusted gateway sends `POST /v1/policy-registrations` with `sender` (the
authenticated repository), `ref` (the verified full Git branch ref
`refs/heads/…`) and a nonempty `policies` array. The
[request schema](policy-registration.schema.json) defines the body. The ledger
rejects invalid Git branch refs, duplicate JSON object keys at any depth and
bodies over 2 MiB. It validates the whole batch before writing any entry. Every
entry carries `source`, which must equal `sender`, the relative directory
`path` (`.` for the root), `commit`, `version` and the complete parsed
[policy document](policy-document.md). The entry and document versions must
identify the same numeric version.

The key is source repository, directory, full ref and numeric version
(why:DEC-0044). `A.B` and `A.B.0` identify one version. A successful request
returns HTTP 200 and a [receipt](policy-registration-receipt.schema.json) with
one outcome in request order. Each outcome contains the submitted document's
computed digest. `created` appends the first registration for the key.
`unchanged` means the first registration has the same digest. `conflict`
means its digest differs. The first entry keeps its declared envelope version,
commit, sender, document and registration time, including on concurrent or
repeated delivery. The ledger stores the classes, assignments and stages of a
created registration, and its waivers, as rows in the same transaction, so that policies can be
evaluated without parsing the document. Invalid batches return HTTP 400, or 413
for a body above the byte limit.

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
