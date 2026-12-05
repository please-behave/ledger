# Repository monitoring writes

The cockpit uses `POST /v1/repositories/monitoring` to set a monitoring
exception and `POST /v1/repositories/monitoring/clear` to return to full
monitoring. These endpoints are private to the ledger. The gateway does
not forward them. The ledger trusts the cockpit's sender label on the
internal network (why:DEC-0007).

Both endpoints take the exact repository key and the viewer's immutable
provider ID (`actor`) and display name (`actor_name`). See the
[request schema](repository-monitoring.schema.json). A set request requires
both `mode` and `note`. A clear request omits both.

Setting stores the supplied values and the ledger's time of the change
as current state (why:DEC-0032). An identical setting, including the actor
fields, preserves the existing timestamp. Clearing removes the current
setting and succeeds even if the repository already has full monitoring.
The [repository overview](../read/repository-overview.md) exposes the result.
Consumers must escape the note and actor fields when displaying them.

Both endpoints return `204` on success, `400` for invalid input, and
`404` if neither inventory nor any attestation contains the exact key.
