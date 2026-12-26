# Viewer access

Producer: the ledger. Consumer: the cockpit. All paths of this API start with `/v1/`; the compatibility version is in [api.yaml](api.yaml). [viewer-access.schema.json](viewer-access.schema.json) defines the structure of the response.

## Viewer

Every read of this API, including this one, names its viewer in the request header `X-Viewer-Id`. The value is the immutable platform user ID of the signed-in person as a decimal integer without sign, spaces or leading zeros, from 1 up to 9223372036854775807. The consumer supplies it from its authenticated session and never from client input (why:DEC-0069, why:DEC-0007). The ledger answers `400` to a read without the header, with more than one such header or with an invalid value, before any other check. The viewer is not a query parameter, so it never appears in a URL or a log line. The health probes do not carry a viewer.

A read may also carry the request ID defined by the [request correlation contract](../ingest/request-correlation.md).

## Read

`GET /v1/viewer/access` answers with `200` and `"eligible": true` when the viewer may sign in, and `"eligible": false` otherwise, together with the [time zone](#time-zone) and the [version](#ledger-version) of the ledger: `{"eligible": true, "time_zone": "Europe/Berlin", "ledger_version": "1.2.3"}`.

A viewer may sign in when stored repository access lists them for any repository, whatever permission it grants and whatever the access covers. Access counts only while its read time is not older than the maximum age, which the ledger configures (`LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS`, default 24 hours), and only for a repository that is not marked gone. A viewer the ledger holds no such access for, or whose access is all stale, is not eligible: the answer is `200` with `false`, never an error.

The read changes nothing.

## Time zone

`time_zone` is the IANA name of the time zone of every calendar day in this API and the ingest API, such as `Europe/Berlin` (why:DEC-0027). The operator sets it for the whole ledger (`LEDGER_TIME_ZONE`, default `UTC`), it is the same for every viewer, eligible or not, and it changes only when the ledger restarts. A consumer takes "today" and every other day from this zone and needs no setting of its own. A day starts at local midnight and has 23, 24 or 25 hours around a clock change. Timestamps do not follow it: they stay in UTC with `Z`. The field is optional in the schema, so adding it keeps the compatibility version; a ledger that does not send it counts days in UTC.

When the operator changes the zone, days follow the new one from then on:

- The end of the days closed before stays where it was, so the last of them can differ from its new boundaries by the offset between the zones. The state of the days after it continues from there, and nothing is counted twice or lost. When that day is not over in the new zone yet, it is read as the present day until it ends.
- The days of the rule results counted before stay as they were, also the day of the change, to which later results are added.
- Reports that keep no days, which read the times of the recorded facts, follow the new zone for past days too.
- Stages and waivers that have not taken effect yet move to the new zone.

## Ledger version

`ledger_version` is the version of the release that answers, as `MAJOR.MINOR.PATCH` without a leading `v`, and the same for every viewer. While instances of two releases run side by side, it is that of the instance that answers. A build that is no release omits the field. The field is optional in the schema, so adding it keeps the compatibility version.

## Visibility

Every read of a repository, whether it lists repositories or names one, covers only the repositories the viewer can see (why:DEC-0069). A viewer can see a repository when stored access that is not older than the maximum age lists them for it, or when the repository is public and such access lists them for any other repository of the same owner that is not marked gone (why:DEC-0069). A repository that is marked gone is deleted: neither rule applies to it, and only viewers who [administer its owner](#owner-administration) can see it (why:DEC-0080). A repository is public when its stored public flag is true; without a stored value it is not public. A repository without a stored flag or listing is visible to no viewer, apart from the administrators of its owner for a deleted or an [unverified](#unverified-repositories) one, so a viewer the ledger holds no access data for sees nothing. What stored access covers does not decide visibility.

Visibility belongs to the repository and not to its name (why:DEC-0081). Access to a renamed repository covers what was recorded under its [former names](../README.md#names-of-repositories). When another repository takes the name of an earlier one, the name leads only to the new one: its viewers see nothing of the earlier repository, which is deleted, and access to the earlier one grants nothing for the new one. A policy that an owner bound stays readable to the viewers of that owner, but they learn the new name of its repository only when they can see it ([names of repositories](../README.md#names-of-repositories)).

A repository the viewer cannot see is treated as one the ledger does not know. Lists omit it from their entries, counts, status groups and pages, a filter or cursor that names it matches nothing or is rejected as an unknown cursor, and a detail read answers as for a missing repository, without a status that tells the two apart. Reads of attestations are scoped the same way: an attestation of an invisible repository is in no list, page or filter result, and a read by its identifier answers `404`. Rule and Rule Set definitions are catalog data and stay visible to every viewer. Their usage, which is the repositories that bind a Rule Set and the `archived` state derived from those bindings, counts only repositories the viewer can see, so a Rule Set bound only in invisible repositories reads as unused.

## Unverified repositories

A repository is unverified while records name it but no [platform sync](../ingest/platform-sync.md) has registered it (why:DEC-0081). No code host states who may see it, so only viewers who [administer the owner](#owner-administration) its name states can see it. A read that names the repository in `repository`, or one of its attestations by identifier, covers it for them. No other read does: it is in no list, page, count or report over more than one repository and in no policy. Only the [repository overview](repository-overview.md) lists it, on request and marked.

## Owner administration

A viewer administers an owner when the stored list of that owner's administrators is `known`, its read time is not older than the maximum age and it lists the viewer (why:DEC-0043). A list that is stale, `unknown` or missing grants no administration, and the answer is `false`, never an error. Access to repositories does not count. The [repository overview](repository-overview.md#owner-administration) reports it per entry.
