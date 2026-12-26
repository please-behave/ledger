# Policy bindings and history

`GET /v1/policy-bindings?platform=…&host=…&owner=…` addresses an owner by the
same fields as on [binding writes](../ingest/policy-bindings.md). The caller
supplies `X-Viewer-Id`. A viewer must have fresh collaborator access to a
repository of that owner that has not gone. An unknown or invisible
owner returns empty lists, a null cursor and `viewer_administers_owner: false`.

The [response](policy-bindings.schema.json) contains `bindings`, ordered by
source, directory and branch, with the actor and time of the current bind.
`registration` gives the current state at the bound repository, directory and
branch: its `registration` identifier, the original version or `null`, commit and
registration time. It is null until a state is registered. `viewer_administers_owner`
reports whether the viewer administers that owner (REQ-0087).

A binding belongs to the repository whose policy was bound (why:DEC-0081), and
it stays with that repository when its name changes. The `source` of a binding
and of an event is the current name of the repository for a viewer who can see
it, and otherwise the name it was bound under
([names of repositories](../README.md#names-of-repositories)). When a
[platform sync](../ingest/platform-sync.md) no longer finds the repository, the
policy stays in force. The binding then carries `deleted_at`, the completion
time of that sync as in the
[repository overview](repository-overview.md), if the viewer can
[see the deleted repository](viewer-access.md#visibility), and omits the field
otherwise. When another repository took the name that a policy is shown under and
its policy at the same directory and branch is bound too, two bindings have the
same `policy`. The field is optional, so adding it keeps the compatibility
version.

`history` contains bound and unbound events newest first, using event ID to
break timestamp ties. `limit` ranges from 1 to 200 and defaults to 100.
Pass the returned `next_before` as `before` with the same owner to get the next
page. A null cursor means there is no further page. A well-formed cursor
that does not belong to the requested owner returns an empty history.
Malformed parameters return `400`. Only the history is paged.

Consumers must escape the source fields and actor name when displaying them.
