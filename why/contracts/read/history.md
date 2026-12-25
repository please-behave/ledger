# Attestation history

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [history.schema.json](history.schema.json) defines the response and describes the decoded filter values in `$defs.filters`. The summary fields follow the [Attestation contract](attestation.md); each summary carries `auth_method`, which is `null` when the attestation recorded no authentication method, meaning "not recorded" and never "not authenticated".

## Read

`GET /v1/attestations` answers with `200` and a JSON array of summaries for attestations from every execution point, ordered by identifier from greatest to smallest, which is from newest to oldest. The array is empty when nothing matches.

| Query parameter | Meaning |
| --- | --- |
| `limit` | The greatest number of summaries to return, an integer from 1 to 200. Defaults to 100. |
| `before` | A UUID. Only attestations with a smaller identifier are returned. Without it the page starts at the newest attestation. The identifier need not belong to a stored attestation. |
| `repository` | A URL-encoded normalized repository identity, for example `github.com%2Fowner%2Frepository`. Only attestations of that repository match, ignoring case. Omit it to include all repositories. |
| `sender` | Matches the exact stored sender. |
| `overall` | Matches the stored overall status. The allowed values are `PASS`, `FAIL` and `ERROR`. |
| `execution_point` | Matches attestations whose execution points include the exact value. Execution point names are open-ended. |
| `context` | Matches the exact stored context. Attestations without a context never match. |
| `q` | Splits the value on Unicode whitespace. Each term must occur as a literal, case-insensitive substring in the repository or sender. Different terms may match different fields. |
| `rule_source`, `rule_path`, `rule_id` | One rule identity, all three together. Only attestations with a result of that rule match. The values follow the series of one rule in the [rule effectiveness report](rule-effectiveness-report.md#series-of-one-rule): `rule_source` and `rule_path` are empty for a result without rule metadata, which `rule_id` names by its result ID, and `rule_id` is not empty. |
| `rule_version` | Requires the rule identity. Only results of that rule with exactly this version match; it is empty for a result without a version in its rule metadata, and otherwise a version of the [attestation envelope](../ingest/attestation.md). |
| `rule_status` | Requires the rule identity. Only results of that rule with this status match: `PASS`, `FAIL`, `ERROR`, `NOT_RUN` or `WARN`, the result statuses of the [attestation](attestation.md). |
| `platform`, `host`, `owner` | One organization, all three together, with the values and the comparison of the organization filter of the reports ([scope and period](compliance-report.md#scope-and-period)). Only attestations of the repositories that the inventory holds for that owner match. |
| `mine` | Exactly `true`. Only attestations of the viewer's repositories match, by the rule of the `mine` filter of the reports: those whose fresh stored access lists the viewer with `push`, `maintain` or `admin` and that are not marked gone. |
| `from`, `to` | A period of the reports, both together: calendar dates `YYYY-MM-DD` in the [time zone of the ledger](viewer-access.md#time-zone), both included, `to` not before `from` and not after today, at most 400 days. Only attestations that the ledger received on one of its days match. |

The read includes the attestations of archived repositories; it has no `include_archived` parameter. [Attestation count](attestation-count.md) states how many attestations all pages return for the same filters.

## Filter parameters

The Read API uses the following form wherever an endpoint declares a repeatable filter. Supply each URL-encoded value in its own occurrence, for example `sender=ci&sender=release-bot&overall=PASS`. Values of the same filter are combined with OR, and different filters are combined with AND. An omitted filter imposes no restriction.

Each repeatable filter accepts up to 10 occurrences, including duplicates. Each decoded value must contain 1 to 256 Unicode characters and must contain no NUL character. A `q` value must contain at least one term. An allowed sender or execution point with no matching attestations yields an empty result.

The history read declares `sender`, `overall`, `execution_point`, `context` and `q` as repeatable filters; each rule parameter appears at most once, and one result must satisfy the rule identity, `rule_version` and `rule_status` together. The answer is `400` for invalid filter values, exceeded limits, unknown parameters or repetitions of any other parameter, for a rule parameter without the complete rule identity, for an organization filter without all three of its parameters or with an invalid value, for `mine` with another value than `true`, and for one of `from` and `to` without the other or an invalid date or period. It is also `400` when `limit` is outside the integer range 1 to 200, `before` is invalid, or `repository` is empty or contains a NUL character.

## Paging

A reader pages by passing the identifier of the last summary it received as `before` and keeping the same filters, including `repository`. All filters are applied before the page limit. A page with fewer summaries than `limit` is the last one. Identifiers follow the receipt time, so an attestation received between two page reads never enters the pages still to come; one that the gateway received earlier and [delivered late](../ingest/attestation.md#delivery) appears at its receipt time, in a page still to come or in none. Every matching attestation that was stored when the first page was read is returned exactly once.

Only attestations of repositories the viewer can see ([visibility](viewer-access.md#visibility)) are in scope. A `repository` or organization filter naming another one matches nothing, as an unknown one does, and a `before` identifier of an invisible attestation pages through the visible ones as any other identifier does.

The read changes nothing.

The ledger resolves `linked_commit` only for the returned page.
