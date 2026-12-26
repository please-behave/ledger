# Repository monitoring writes

The cockpit uses `POST /v1/repositories/monitoring` to set a monitoring
exception and `POST /v1/repositories/monitoring/clear` to return to full
monitoring. These endpoints are private to the ledger. The gateway does
not forward them. The ledger trusts the cockpit's sender label on the
internal network (why:DEC-0007).

Both endpoints take the repository key in `host/owner/name` form, with at
most 2,048 Unicode characters before and after lowercasing, and the viewer's immutable
platform user ID (`actor`, a decimal integer without sign, spaces or leading
zeros, from 1 up to 9223372036854775807) and display name (`actor_name`). See the
[request schema](repository-monitoring.schema.json). A set request requires
both `mode` and `note`. The note has at most 1,000 Unicode characters and
contains a non-whitespace character. A clear request omits both.

Setting stores the supplied values and the ledger's time of the change
as current state (why:DEC-0064). An identical setting, including the actor
fields, preserves the existing timestamp. Clearing removes the current
setting and succeeds even if the repository already has full monitoring.
Each setting that changes the current state and each clearing that removes
it also appends an event to the monitoring history in the same transaction
(why:DEC-0072). A write that changes nothing appends none. The
[monitoring history read](../read/monitoring-history.md) serves the events.
The [repository overview](../read/repository-overview.md) exposes the result.
Consumers must escape the note and actor fields when displaying them.

A write is accepted only when stored access of that repository, read no
longer ago than the maximum age (`LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS`, see
the [viewer access contract](../read/viewer-access.md)), lists the actor as an
administrator (why:DEC-0069). Access to another repository, including as
administrator of a public one, does not count. A repository without such
access has no administrator.

Both endpoints return `204` on success, `400` for invalid input, `404` if
neither inventory nor any attestation contains the key, and `403` if the
actor is not an administrator of the repository according to current stored
access. The key is checked before the actor.

## Renamed repositories

When a repository is renamed, the [platform sync](platform-sync.md) that
establishes it moves the setting from the former name to the present
repository with its mode, note, actor and time (why:DEC-0080). A setting that
the present repository already has stays, and that of the former name ends. The
monitoring history records the move at the time of the sync, as a `clear` of
the former name and a `set` of the present repository. Both events name the
person who made the setting, because no other person changed it.
