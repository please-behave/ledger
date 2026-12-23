# Policies of an organization as of a day

`GET /v1/policy-bindings/as-of?platform=…&host=…&owner=…&date=…` states what
the policies bound to one owner required at the end of a day. The owner is
addressed as on the [policy compliance summary](policy-summary.md), and `date`
is a calendar date `YYYY-MM-DD` in the
[time zone of the ledger](viewer-access.md#time-zone) that is not after today. The caller
supplies `X-Viewer-Id`. A missing, repeated, unknown or invalid parameter returns
`400`. The compatibility version is in [api.yaml](api.yaml) and the
[response schema](policies-as-of.schema.json) defines the shape.

It is a read of its own, so that the summary keeps its contract for today's
callers: it says what was required, not how repositories stood.

## Access

Access is as on the summary: an owner of whom the viewer sees no repository, an
unknown owner and an owner without bindings return no policies and a
`bindings_recorded_since` of `null` ([visibility](viewer-access.md#visibility)).
Repository identities that a policy names, in a class of type `repositories` and
in waivers, are listed only for repositories the viewer can see.

## Policies

`bindings_recorded_since` is the day of the first recorded binding event of
the owner, bound or unbound, or `null` without one. On a day before it there
are no policies.

`policies` holds the policies whose binding by the owner was in force at the
end of the day, as the [point in time](point-in-time-report.md) report decides
them: the newest binding event before then is a binding, and each policy is at
the state that was current then. They are ordered by source, path and
ref, with the `source`, `path` and `ref` of the
[summary](policy-summary.md) and the
[state](policy-registrations.md#policy-states-in-other-reads) that names it.

`classes` are the class definitions of that state, ordered by identifier,
with `id` and `type`; an attribute class also has the property `name` and its
`values`, and a class of type `repositories` its `repositories`.

`assignments` are ordered by `position`, each with its Rule Set `set` and the
identifiers of its `classes`, as on the summary. `required_since` is the date
of its first stage. `stage` is the stage in force on the day, with `date` and
`minimum_version`, or `null` before the first; it is the summary's `stage` as
of that day. `stages` lists every stage of the state in date order, each with
`started` true when it had started by that day and false when it was still
ahead; the first not started is the summary's `next` without its counts.

`waivers` are the waivers declared in that state, ordered by repository and
Rule Set, with `reason`, `expires` and `in_force`, which is true while the
waiver had not yet expired on the day.

## Limits

The read replays only what the ledger stores: binding events, registrations
with their time, and each registered state whole. It does not know which
repositories belonged to a class on the day (the reports and the point in time
report say that for the repositories), and a policy registered after the day is
not seen even if its commit is older. The read changes no stored data.
