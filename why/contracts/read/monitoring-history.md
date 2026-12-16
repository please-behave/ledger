# Repository monitoring history

`GET /v1/repositories/monitoring-history` returns a JSON array with the changes
of the monitoring mode of one repository, newest first (why:DEC-0048). The
[response schema](monitoring-history.schema.json) defines the entries and
[api.yaml](api.yaml) the compatibility version. The ledger appends an event
for each [monitoring write](../ingest/repository-monitoring.md) that changes
the current setting and keeps it after the setting is cleared.

Each entry carries its decimal `id`, `event` and the time `occurred_at`, as
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml)
defines timestamps. A `set` event carries the `mode` (`lenient` or `ignored`)
and the `note` that became current. A `clear` event, which returns the
repository to full monitoring, carries `null` for both. `actor` is the
immutable platform user ID and `actor_name` the display name of the viewer who
made the change. Consumers must escape the note and the actor fields when
displaying them.

Entries are ordered by descending `occurred_at`, then descending `id`. The
history starts when it is introduced: a repository whose setting exists from
before has one `set` event with the stored time and actor, and a repository
without any setting then has no event.

| Query parameter | Meaning |
| --- | --- |
| `repository` | Required repository key, compared ignoring case, not empty and without a NUL character. |
| `limit` | Page size from 1 to 200. Defaults to 100. |
| `before` | Exclusive cursor. Pass the last entry's decimal `id`, keeping the same repository. The event must belong to that repository. |

Only a repository the viewer can see ([visibility](viewer-access.md#visibility))
has a history. For any other repository, including an unknown one, the answer
is an empty array, and a cursor is rejected as it names no event in scope.

| Status | Meaning |
| --- | --- |
| `200` | A page of events. An empty array means that nothing matches or the page is exhausted. A page shorter than `limit` is the last one. |
| `400` | `repository` is missing, empty or contains a NUL character, a parameter is repeated, unknown or invalid, or the cursor names no event of the repository in scope. |

The read leaves stored data unchanged.
