# Exemptions report

`GET /v1/reports/exemptions` lists, for the visible repositories of a scope,
the intervals in which a repository was monitored leniently or ignored and in
which a required Rule Set was waived (why:DEC-0067). It takes the scope and the
period of the [compliance over time report](compliance-report.md#scope-and-period),
which also defines `repositories`, the visibility and the errors. The
[response schema](exemption-report.schema.json) defines the shape and
[api.yaml](api.yaml) the compatibility version.

Repositories archived today count only with `include_archived=true`, and a
deleted repository does not count
([archived and deleted repositories](compliance-report.md#archived-and-deleted-repositories)).

The report reads the state intervals; `recorded_since` is the day of the
earliest one that has begun
([recorded since](compliance-report.md#recorded-since)).

`exemptions` holds each such interval that intersects the period, newest first
by `start`, monitoring intervals before waived ones that begin at the same
time. `end` is `null` for an interval that still holds.

A monitoring interval, of `kind` `lenient` or `ignored`, begins with a `set`
event of the [monitoring history](monitoring-history.md) and ends with the next
event of its repository. It carries the `note`, the `actor` and the
`actor_name` of that event. Monitoring applies to all Rule Sets, so the policy
and Rule Set scopes list the monitoring intervals of every repository in
scope.

A waived interval, of `kind` `waived`, is an interval in which a counted Rule
Set had the outcome `waived`, with its `set` and `history_start` as in the
[violation duration report](violation-report.md). `waiver` is the waiver that
applied when it began: of the waivers for the repository and Rule Set in the
states of the policies its owner bound that were registered by then and had not
expired, the one that expires last. It carries the `reason`, the `expires` date,
the `policy` version and the `sender` that registered it, or is `null` when no
such waiver is stored. The sender is the repository of the policy; a viewer who
cannot see it reads the [name it was bound under](../README.md#names-of-repositories)
instead.

Consumers must escape the note, the reason and the actor fields when
displaying them. The read changes no stored data.
