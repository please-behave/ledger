# Latest releases

`GET /v1/releases/latest` returns the newest recorded release of every
repository that has a release. The ledger selects each repository's release
by greatest receipt time, breaking ties by descending version text. It then
applies the [release filters](releases.md#filters), ordering and paging.
A repository may be selected by one or more `repository` values, matched ignoring case,
using the shared repeatable filter form. A repository whose newest release
does not match is omitted even if an older release matches.
The cursor may identify a release that has since been superseded. Only
repositories the viewer can see ([visibility](viewer-access.md#visibility))
are selected, and a cursor naming another repository is rejected as unknown.

The latest releases take `verdict=true` as the
[release history](releases.md#verdict) does.

The compatibility version is in [api.yaml](api.yaml). The
[response schema](releases.schema.json) defines the list entries and cursor.
