# Hook coverage report

`GET /v1/reports/hook-coverage` states, for the visible repositories of a
scope, the share of the commits checked within a period to which local hook
runs resolve (why:DEC-0067, why:DEC-0068). It takes the scope and the period of
the [compliance over time report](compliance-report.md#scope-and-period), which
also defines `repositories`, the visibility and the errors. The
[response schema](hook-coverage-report.schema.json) defines the shape and
[api.yaml](api.yaml) the compatibility version.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

`recorded_since` is the day of the earliest first check of a commit in the
repositories in scope
([recorded since](compliance-report.md#recorded-since)).

The report reads the commit summaries (REQ-0128): a commit counts on the UTC
day on which the ledger received the first check attestation that reports it,
when that day lies in the period. It is `covered` when at least one run
resolves to it through a link of a push record under the newest-link rule of
the [commit pushes read](commit-pushes.md). `share` is the covered commits per
checked commit, `null` without checked commits.

`commits`, `covered` and `share` count over the period, and `days` holds one
entry per day of the period in order with the same counts. `by_repository`
counts per repository, and `by_sender` per repository and the `sender` and
`agent` of the check attestation that first reported the commit, `agent`
`null` when it named none. Both are ranked from the lowest share, then by most
commits, then by repository, sender and agent in code point order, a missing
agent first. Each holds at most the first 100 `entries` and states in `total`
how many there are.

## Gaps

Coverage measures missing local evidence and never intent; a commit without
linked runs is not a bypass. Known causes of a gap:

- The commit was made with a CLI older than push records and commit links.
- The Git hooks were not installed in the clone that made the commit.
- The push record or the runs failed to reach the ledger.
- The platform created the commit, such as a squash or merge commit of a pull
  request, which no local hook saw.
- The push record was truncated and leaves out some of the pushed commits.

The read changes no stored data.
