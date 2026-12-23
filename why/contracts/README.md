# API contracts

An API is a compatibility boundary between a producer and its consumers. A contract defines one part of that boundary; contracts in the same API share one compatibility version.

| API | Contract |
|---|---|
| Ingest | [Attestation Envelope](ingest/attestation.md), [Rule Registration](ingest/rule-registration.md), [Release Fact](ingest/release-fact.md), [Deployment Target Registration](ingest/target-registration.md), [Deployment Fact](ingest/deployment-fact.md), [Repository Monitoring Writes](ingest/repository-monitoring.md), [Request Correlation](ingest/request-correlation.md), [Policy Registration](ingest/policy-registration.md), [Policy Document](ingest/policy-document.md), [Policy Binding Writes](ingest/policy-bindings.md) |
| Read | [Latest Attestations](read/latest.md), [Attestation](read/attestation.md), [Attestation History](read/history.md), [Attestation Count](read/attestation-count.md), [Registered Rules](read/rules.md), [Registered Rule Versions](read/rule.md), [Where a Rule Runs](read/rule-usage.md), [Latest Releases](read/latest-releases.md), [Release History](read/releases.md), [Release Detail](read/release.md), [Commit Verdict](read/commit-verdict.md), [Policy Registration History](read/policy-registrations.md), [Registered Policy Version](read/policy-registration.md), [Policy Bindings and History](read/policy-bindings.md), [Compliance Over Time Report](read/compliance-report.md), [Violation Duration Report](read/violation-report.md), [Exemptions Report](read/exemption-report.md), [Point in Time Report](read/point-in-time-report.md), [Rule Effectiveness Report](read/rule-effectiveness-report.md), [Hook Friction Report](read/hook-friction-report.md), [Hook Coverage Report](read/hook-coverage-report.md) |
| Rule Digest | [Canonical Rule Digest](rule-digest/digest.md), [Canonical Policy Digest](rule-digest/policy-digest.md) |

## Representation

Each API directory contains an `api.yaml`, validated by the [contract index schema](https://github.com/why-first/why/blob/main/spec/contract-index.schema.json) of the Why specification. The index records the stable `API-NNNN` ID, the name, the compatibility version and the contracts. Each contract records a globally unique, stable `CON-NNNN` ID, a name, a Markdown document, an optional structural JSON schema and the requirements it specifies. IDs are never reused. Document and schema paths are relative to the index, stay inside the directory and are not reached through symbolic links.

## Repository identities

A repository identity, and its host, owner or name where a contract carries
them apart, is compared case-insensitively in every contract (DEC-0011). The
ledger stores and returns the lowercase form, and an exact comparison in a
contract compares lowercase forms. Documents the ledger keeps as received,
such as an attestation envelope or a policy document, keep the case in which
they were submitted.

## Authority

Requirements state the product promises; contracts define their exact interfaces. A structural schema defines fields, types and representable constraints. Its Markdown document defines meaning, sequencing, errors and conditions that need validation beyond the schema. Do not repeat field tables or bounds in both places.

Contracts and requirements must agree. Resolve contradictions with the owner; existing code never silently changes a contract.
