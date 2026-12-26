# Policy binding writes

The cockpit uses `POST /v1/policy-bindings` to bind a policy and
`POST /v1/policy-bindings/remove` to unbind it. Both endpoints are private to the
ledger. The gateway does not forward them. The ledger trusts the cockpit's
sender label on the internal network (why:DEC-0007).

Both use the same [request](policy-bindings.schema.json). The owner uses the
platform, host and owner name from the platform sync; host and owner name are
compared ignoring case. The policy uses the repository, directory and full
branch ref from the [registration contract](policy-registration.md). The
repository is given by any of its [names](../README.md#names-of-repositories),
and the binding belongs to the repository that the name leads to: it stays
through a rename and when the repository is deleted, and it does not move to
another repository that takes the name. The cockpit supplies the authenticated
viewer's platform user ID as `actor` and their display name as `actor_name`,
as on [monitoring writes](repository-monitoring.md).

The actor must be on the owner's fresh, known administrator list (REQ-0087).
A change appends an event with the actor and the ledger's time. Repeating a
bind while it is active or an unbind while it is inactive appends no event.
A policy can be bound before it has any registrations, and before any record
or sync names its repository, which is then
[unverified](../read/viewer-access.md#unverified-repositories).

An unbind names the policy as the actor
[reads it](../README.md#names-of-repositories): an actor who cannot see the
repository of the policy ends its binding only under the name it was bound
under, and any other name counts as inactive. An unbind under a name that
another repository has taken ends the binding of that other repository first.
When there is none, it ends the binding of the earlier repository that the actor
reads under that name. The event of an unbind keeps the name that the policy was
bound under.

`LEDGER_POLICY_MAX_BINDINGS_PER_OWNER` is a positive whole number and defaults
to 100. It applies to active bindings only. At or above the limit, an owner
can still repeat an existing bind or unbind a source.

Both endpoints return `204` on success, `400` for invalid input and `403` when
the actor does not administer the owner. A new bind at or above the limit
returns `409`.
