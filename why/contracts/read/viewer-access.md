# Viewer access

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [viewer-access.schema.json](viewer-access.schema.json) defines the structure of the response.

## Viewer

Every read of this API, including this one, names its viewer in the request header `X-Viewer-Id`. The value is the immutable platform user ID of the signed-in person as a decimal integer without sign, spaces or leading zeros, from 1 up to 9223372036854775807. The consumer supplies it from its authenticated session and never from client input (why:DEC-0069, why:DEC-0007). The ledger answers `400` to a read without the header, with more than one such header or with an invalid value, before any other check. The viewer is not a query parameter, so it never appears in a URL or a log line. The health probes do not carry a viewer.

A read may also carry the request ID defined by the [request correlation contract](../ingest/request-correlation.md).

## Read

`GET /v1/viewer/access` answers with `200` and `{"eligible": true}` when the viewer may sign in, and `{"eligible": false}` otherwise.

A viewer may sign in when stored repository access lists them for any repository, whatever permission it grants and whatever the access covers. Access counts only while its read time is not older than the maximum age, which the ledger configures (`LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS`, default 24 hours), and only for a repository that is not marked gone. A viewer the ledger holds no such access for, or whose access is all stale, is not eligible: the answer is `200` with `false`, never an error.

The read changes nothing.

## Visibility

Every read of a repository, whether it lists repositories or names one, covers only the repositories the viewer can see (why:DEC-0069). A viewer can see a repository when stored access that is not older than the maximum age lists them for it, or when the repository is public and such access lists them for any other repository of the same owner that is not marked gone (why:DEC-0069). A repository is public when its stored public flag is true; without a stored value it is not public. A repository without a stored flag or listing is visible to no viewer, so a viewer the ledger holds no access data for sees nothing. What stored access covers does not decide visibility.

A repository the viewer cannot see is treated as one the ledger does not know. Lists omit it from their entries, counts, status groups and pages, a filter or cursor that names it matches nothing or is rejected as an unknown cursor, and a detail read answers as for a missing repository, without a status that tells the two apart. Reads of attestations are scoped the same way: an attestation of an invisible repository is in no list, page or filter result, and a read by its identifier answers `404`. Rule and Rule Set definitions are catalog data and stay visible to every viewer. Their usage, which is the repositories that bind a Rule Set and the `archived` state derived from those bindings, counts only repositories the viewer can see, so a Rule Set bound only in invisible repositories reads as unused.

## Owner administration

A viewer administers an owner when the stored list of that owner's administrators is `known`, its read time is not older than the maximum age and it lists the viewer (why:DEC-0043). A list that is stale, `unknown` or missing grants no administration, and the answer is `false`, never an error. Access to repositories does not count. The [repository overview](repository-overview.md#owner-administration) reports it per entry.
