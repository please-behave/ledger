# State changes between two days

Producer: the ledger. Consumer: the cockpit. The compatibility version is in
[api.yaml](api.yaml).
[state-changes-report.schema.json](state-changes-report.schema.json) defines
the response.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

`GET /v1/reports/state-changes` names the repositories whose state changed
between two days. It takes the scope and period parameters of the reports,
under the shared rules of
[scope and period](compliance-report.md#scope-and-period): one repository or
an attribute selection (every visible repository, an organization, the
viewer's own, a class, a custom property). A policy or Rule Set scope, and a
missing, repeated, unknown or invalid parameter, return `400`. `from` and `to`
are the two days compared; the days between them are not read.

The state of a repository on a day is the one that the
[compliance report](compliance-report.md#days) counts in `states` on that day:
`in_order`, `to_fix`, `not_checked` or `exempt` at the end of the day, or
`null` where the repository had no state then, which the compliance report
counts as `without_history`. It is read from the kept end-of-day state or from
the intervals, as the compliance report reads it, so the changes listed here
add up to the difference of its counts between the two days. A change of the
head between current, pending and overdue while monitoring is `lenient` is no
state change.

`repositories` is the number of visible repositories in scope. `total` is the
number of those whose state at the end of `to` differs from their state at the
end of `from`. `transitions` holds, for each pair of states that occurs, `from`,
`to` and the number of these repositories, ordered by the pair. `entries` names
at most 500 of them, each with its `repository` and its state on each of the
two days: first those whose state on `to` is `to_fix` and on `from` is not, then
the others, each group ordered by repository. A repository whose state on
`from` is `null` is new to the history; it never appears as changed from a
state it did not have. A state that held only between the two days is not
reported.
