# Registered Rule Sets

The ledger serves this read to the cockpit. The compatibility version is in
[api.yaml](api.yaml). The [response schema](rule-sets.schema.json) also defines
the decoded cursor.

`GET /v1/rule-sets` returns `200` and a JSON array with one summary per Rule Set
identity (`source`, `path` and `id`). Each summary describes the greatest
registered `version`, comparing major, minor and patch numerically, with an omitted patch treated as zero. Its `name`
is the stored name or the local ID when the name is absent. The ledger omits
`description` when absent. The `member_count` includes every member of that
version, including disabled members.

Each summary has `archived` ([DEC-0005](../../decisions/DEC-0005.yaml)). It is
`true` when no repository has a current binding of any version of the set.
A current binding is one that [the compliance read](rule-set-compliance.md)
reports: a binding with the `check` execution point in the newest `check`
attestation of a repository, whether or not that repository is archived. Only
repositories the viewer can see ([visibility](viewer-access.md#visibility))
count, so a set bound only in other repositories is archived for that viewer. The
optional `include_archived` query parameter is `true` or `false`, defaults to
`false` and returns archived sets only when `true`. The filter applies before
the page limit, and a malformed value returns `400`.

The ledger uses the [registered rules paging conventions](rules.md).
It applies the same display-name and identity ordering, the same `limit`
and `before` parameters, but no `q`, and the same validation and scan rules to the
Rule Set registry. Build the cursor from the last Rule Set summary, including
its `scan` object. The scan counts registered Rule Set versions.

The ledger returns texts as stored and leaves registrations unchanged.
Consumers must treat the texts as untrusted and escape them for display.
See [Registered Rule Set versions](rule-set.md) for the history of an identity.
