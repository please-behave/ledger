# Ledger

[![build](https://github.com/please-behave/ledger/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/please-behave/ledger/actions/workflows/ci.yml) [![audit](https://github.com/please-behave/ledger/actions/workflows/dependency-audit.yml/badge.svg?branch=main)](https://github.com/please-behave/ledger/actions/workflows/dependency-audit.yml) [![release](https://img.shields.io/github/v/release/please-behave/ledger?display_name=tag&sort=semver)](https://github.com/please-behave/ledger/releases) [![license](https://img.shields.io/badge/license-PolyForm%20Noncommercial%201.0.0-3949ab.svg)](https://polyformproject.org/licenses/noncommercial/1.0.0/)

[![tests](https://christianpflugradt.github.io/badges-and-stuff/please-behave-ledger/tests.svg)](https://christianpflugradt.github.io/badges-and-stuff/) [![coverage](https://christianpflugradt.github.io/badges-and-stuff/please-behave-ledger/coverage.svg)](https://christianpflugradt.github.io/badges-and-stuff/) [![LOC](https://christianpflugradt.github.io/badges-and-stuff/please-behave-ledger/loc.svg)](https://christianpflugradt.github.io/badges-and-stuff/)

The ledger of the Please Behave platform.

To run it, use a version of the [Please Behave platform](https://github.com/please-behave/platform): it names versions of all components that were tested together and explains the installation.

## Running

The ledger stores its data in PostgreSQL and is configured through environment variables. A variable that is set but empty counts as unset:

| Variable | Meaning |
|---|---|
| `LEDGER_DATABASE_URL` | PostgreSQL connection URL. Required. |
| `LEDGER_BIND_ADDR` | Address and port to listen on. Defaults to `0.0.0.0:8080`. Replaces `LEDGER_LISTEN_ADDRESS`, which stops the start when it is set. |
| `LEDGER_OVERVIEW_HEARTBEAT_STALE_SECONDS` | Maximum age of a completed sync in positive whole seconds. Defaults to `3600`. |
| `LEDGER_OVERVIEW_GRACE_SECONDS` | Grace period for a head without evidence in whole seconds, including zero. Defaults to `3600`. |
| `LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS` | Maximum age of stored repository access in positive whole seconds before it stops granting sign-in. Defaults to `86400`. |
| `LEDGER_TIME_ZONE` | IANA name of the time zone of all calendar days, such as `Europe/Berlin`: the days of the reports, stage dates and waiver expiries. Set the same value on every instance. Defaults to `UTC`. An unknown name stops the ledger at start. Timestamps stay in UTC. |
| `LEDGER_LOG` | Log filter directive in the `tracing` filter syntax, such as `info` or `ledger=debug`. Defaults to `info`. An invalid value fails the start. |
| `LEDGER_OVERVIEW_OVERDUE_STEP_SECONDS` | Comma-separated step starts in whole seconds after the grace period, beginning at zero and strictly increasing. Defaults to `0,86400,259200,604800` (immediately, then at 1, 3 and 7 days overdue). |

`ledger migrate` applies the embedded migrations and logs each applied migration's version and name. If it applies none, it logs that the schema is already up to date. One migration removes the storage of policy registrations by version; while a registration stored there has no policy state, `ledger migrate` applies nothing and says so, so upgrade from a release before 2.0.0 by running `ledger migrate` of release 2 (image `ghcr.io/please-behave/ledger:v2.0.0`) first. A migration waits one second for a lock; when another session, such as a backup, holds it longer, `ledger migrate` tries again for about a minute before it fails. Starting `ledger` never migrates.

The update to 4.0.0 needs an interruption: stop all instances of earlier releases, back up the database, run `ledger migrate` of the new release and start it. The migration keys everything the ledger keeps by repository instead of by name, in one transaction, so a failure leaves the database as it was. An instance of an earlier release cannot work with the new schema, and going back to one needs the backup. After the start, the backfills below count the stored records again; until they complete, reports over past days can be incomplete.

`ledger migrate --check` changes nothing. It logs one `pending migration` line for each pending migration with `version`, `name` and `contracting`, for a contracting one also `oldest_running_release`, the oldest release whose instances may still run while it is applied, and ends with a summary. Its exit code is 0 when nothing is pending, 10 when the pending migrations are compatible with running instances of the previous release or the database is empty, 11 when at least one of them is contracting, and 1 when the check failed, also for a database with migrations this build does not know. The contracting migrations are listed in [migrations/contracting.txt](migrations/contracting.txt).

`ledger healthcheck` requests `/readyz` of the instance in the same container on the loopback address at the port of `LEDGER_BIND_ADDR`, with a timeout of two seconds. It exits with 0 on a success status and otherwise with 1 and one line on standard error that says why. It needs no other setting and opens no database connection. The image exposes port 8080, runs as the unprivileged user 65532, has no shell and declares no `HEALTHCHECK`; the setup that runs the container decides whether and how often to call the command, for example as `["CMD", "/usr/local/bin/ledger", "healthcheck"]`.

After start, once the schema is present, `ledger` backfills in the background what the ingest of an earlier release did not keep: it adds the stored results to the report aggregates and derives the commit summaries and Rule Set versions seen from the stored push records, links and attestations, recomputes the kept Rule Set completeness and the policy state derived from it once under the current rules, writes the end-of-day state of each repository for the days before the first daily close, and recomputes the kept policy state once so that each policy summary dates its unmet Rule Sets, which fills `unmet_since` in the repository overview while it runs, and recomputes that of the owners with bindings once so that it follows policy repositories that were renamed, a batch of repositories per transaction, and logs its progress. A daily close in the background keeps the end-of-day state of each repository for every day that ended at least 15 minutes ago, one instance at a time, and records the last closed day. The database records where each backfill resumes and when it completed; one instance runs a backfill at a time, a restart resumes it, and a completed one does not run again. Nothing counts twice, also after a backfill by hand with the `ledger backfill` of an earlier release. `GET /healthz` answers while the process runs, and `GET /readyz` answers only when the database is reachable and has the schema this build requires.

To change `LEDGER_TIME_ZONE`, stop all instances and start them with the new value; the change needs no migration. Days follow the new zone from then on, and days kept before stay as they are, so the day of the change can differ by the offset between the zones. After the start, a backfill moves the stages and waivers that have not taken effect yet to midnight in the new zone; until it completes, the policy state of a repository can be missing or follow the zone before. The cockpit reads the zone from the ledger. See the [time zone contract](why/contracts/read/viewer-access.md#time-zone).

The ledger accepts attestations with `POST /v1/attestations` and serves them with `GET /v1/attestations`, `GET /v1/attestations/count`, `GET /v1/attestations/latest`, `GET /v1/attestations/newest-by-point` and `GET /v1/attestations/{id}`; the contracts are in [why/contracts](why/contracts).

`GET /v1/commits/detail` serves the attestations that reported or were linked to a commit, with their rule results. See the [commit detail contract](why/contracts/read/commit-detail.md). The gateway forwards the push records of the CLI with `POST /v1/pushes`, which link each pushed commit to its Git-hook runs; a run resolves to its newest link. See the [push record contract](why/contracts/ingest/push.md). `GET /v1/commits/pushes` serves the newest push records that contain a commit, with their hook runs per commit, the pre-push run and the check at each pushed tip; see the [contract](why/contracts/read/commit-pushes.md).

The gateway submits policies with `POST /v1/policy-registrations`. The [registration contract](why/contracts/ingest/policy-registration.md) lists the `LEDGER_POLICY_*` bounds and their defaults. `GET /v1/policy-registrations` serves the [registration history](why/contracts/read/policy-registrations.md) and the current state for one visible policy source, and `GET /v1/policy-registrations/detail` one [registered state](why/contracts/read/policy-registration.md) whole. The state of a policy registered last applies, and a policy needs no version. The ledger compares repository identities ignoring case and stores them in lowercase ([repository identities](why/contracts/README.md#repository-identities)), so a policy may name a repository as the platform displays it.

The cockpit uses the [policy binding write endpoints](why/contracts/ingest/policy-bindings.md) on behalf of owner administrators. `GET /v1/policy-bindings` serves the [active bindings and paged history](why/contracts/read/policy-bindings.md) for a visible owner.

The ledger tells repositories apart by an identity of its own. A [platform sync](why/contracts/ingest/platform-sync.md) that reports the number of a repository under a new name renames it: its history continues, and the former name still [leads to it](why/contracts/README.md#names-of-repositories) until another repository takes it. The policies it registered and their bindings stay with it, also when it is deleted, which the active bindings then state. A viewer who cannot see that repository keeps reading the name the policy was bound under. A repository that records name but no sync has reported is [unverified](why/contracts/read/viewer-access.md#unverified-repositories) and shown only to administrators of its owner.

Trusted collectors send repository inventory, optional per-repository user access and visibility, default-branch head observations and sync heartbeats through the ledger's [internal platform sync endpoint](why/contracts/ingest/platform-sync.md).
The ledger appends a head only when it differs from the nearest stored earlier observation for that repository and branch, or when no earlier observation exists. Exact retries leave the original observation intact.

Every read names its viewer in the `X-Viewer-Id` header and is rejected with `400` without it. `GET /v1/viewer/access` reports whether the viewer may sign in. See the [viewer access contract](why/contracts/read/viewer-access.md), which also defines the repositories a viewer can see: repository-based reads cover only those.

`GET /v1/repositories/commit-verdict` states the verdict a release of a commit would get today; see the [contract](why/contracts/read/commit-verdict.md). `GET /v1/rules/usage` states which versions of a rule the repositories run in their newest check; see the [contract](why/contracts/read/rule-usage.md). `GET /v1/repositories/monitoring-history` serves the changes of a repository's monitoring mode, newest first and paged; see the [contract](why/contracts/read/monitoring-history.md). The reports under `/v1/reports/` count compliance per day, list violations and exemptions, rank rule failures and report hook friction and hook coverage over a period of up to 400 days for one repository, policy or Rule Set or for a selection of the visible repositories (all of them, one owner's, the viewer's own with push access, the members of a class of a policy, those with a custom property value), list the releases and deployments of a period with their verdicts, and state what applied to a repository at a date; see the [compliance over time contract](why/contracts/read/compliance-report.md). `GET /v1/repositories/overview` serves repository status, monitoring settings, the collector heartbeat and the latest check, release and deployment in one read, optionally only for the repositories of a policy assignment, a class of a policy or a custom property value, and on request with the later policy changes and the verdict of the latest commit. See the [repository overview contract](why/contracts/read/repository-overview.md).

Only administrators of a repository can set or clear its monitoring, which the cockpit does through the ledger's [internal monitoring endpoints](why/contracts/ingest/repository-monitoring.md).

The ledger and `ledger migrate` log one JSON object per line on standard error, with the fields of each event at the top level next to `timestamp`, `level`, `message` and `target`. Each completed Read API request emits one line with the message `read request`, and each completed Ingest API request that is not a `GET` or `HEAD` one line with the message `write request`. The `route` field contains the route pattern (for example, `/v1/attestations/{id}`), `status` contains the HTTP response code, and `duration_ms` measures server time through response creation in milliseconds. These lines are `INFO` below status 500 and `ERROR` from 500 up, and they include error responses. They omit query parameters, path identifiers, headers and bodies. Every line written while a request is handled carries its request ID as `span.request_id`: the value of the `X-Request-Id` header when the request carries exactly one valid one, otherwise a generated UUID (see the [request correlation contract](why/contracts/ingest/request-correlation.md)). The health probes write no request line. A failed start and a failed `ledger migrate` end with exit code 1 and one `ERROR` line with the message `the ledger failed` and the reason in `error`; `ledger migrate --check` and `ledger healthcheck` print their failure as plain text.

It is released as the container image `ghcr.io/please-behave/ledger`. Each release also carries the Read API schemas and contract documents as `ledger-read-schemas.tar.gz`; see [the Read API schemas](why/contracts/read/README.md). The purpose and principles of Please Behave are in the [Why repository](https://github.com/please-behave/why).

## Read benchmark

The benchmark of [REQ-0116](why/requirements/REQ-0116.yaml) checks the latency
budgets of [REQ-0063](why/requirements/REQ-0063.yaml) and
[REQ-0157](why/requirements/REQ-0157.yaml) to
[REQ-0160](why/requirements/REQ-0160.yaml) and
[REQ-0181](why/requirements/REQ-0181.yaml), which rest on the
decisions [DEC-0008](why/decisions/DEC-0008.yaml) and
[DEC-0009](why/decisions/DEC-0009.yaml). The budgets give orientation, and
times depend on the machine. The report is a snapshot: write it outside the
repository, for example with `| tee` to a path outside it, and never commit it.

Run it from the repository root with the task, which needs Docker and `zstd`.
It builds a release once and runs those binaries for the whole run, so that an
edit during the run does not change what it measures; the report starts with
the commit and says whether the tree had uncommitted changes. It then starts a
PostgreSQL 17 container with its default settings, runs the benchmark against
it and removes the container with its volume when the run ends, also when it
fails or is interrupted. Before it seeds or restores, it checks the free space
of the Docker volume: 10 GB from 10,000 repositories, otherwise 2 GB. When less
is free, it stops with the space needed and lists leftover `ledger-benchmark`
volumes.

```sh
mise run read-benchmark -- --seed 1 --repositories 1000 --attestations 20000 --repeats 20
```

These are the default seed, volumes and repeat count, a small run for checking
the tool. `--scale` selects the scale profile of REQ-0156, with two days of
attestations at 50,000 a day; a volume flag given with it overrides that one
volume. Add `--access-per-repository 300` for the variant with 3,000,000 access
rows.

```sh
mise run read-benchmark -- --scale
```

The default dataset is the normal check for a change to a read or its SQL. Use
`--scale` for a change to the schema, to indexes or to SQL that reads across all
repositories of an owner.

Seeding the scale profile takes 16 to 20 minutes. The task archives the
seeded data directory with `zstd` before the first measurement, in
`ledger-benchmark` under the XDG cache home (`~/.cache` unless
`XDG_CACHE_HOME` is set), or in the directory outside the repository that
`LEDGER_BENCHMARK_CACHE` names. An archive of the scale profile takes about
530 MB. Its name is made of the profile with all defaults, however the flags
are spelled, the PostgreSQL major version and a hash of the contents of the
dataset generator (`dataset.rs` and `seed.sql`), also of uncommitted changes.
A later run with the same name restores the archive instead of seeding, and a
new archive replaces the older ones of the same profile. Each run applies the migrations with `ledger migrate` and
runs `VACUUM ANALYZE` before it measures. With `--read` and a route path, such
as `--read /v1/policy-bindings/summary`, a run measures only the reads of that
route and no writes; repeat the flag for several routes.

To measure again after a code change without seeding, add `--keep` to the
task: it leaves the container running and prints its name, URL, schema and the
command that removes it. Each checkout has one kept database, whose container
name contains a hash of the repository path; a new `--keep` replaces it. A run
with `--reuse` instead measures that database again: it applies the migrations,
runs `VACUUM ANALYZE` and measures, with the profile the database was seeded
with when the run gives no profile flags. `--explain` replays every measured
read once and prints its plan, not only the slowest reads over budget; with
`--read` it prints the plans of the reads of that route.

```sh
mise run read-benchmark -- --keep
mise run read-benchmark -- --reuse --explain --read /v1/policy-bindings/summary
```

To benchmark a PostgreSQL 17 or later database of your own, use a role that
can create schemas and load the PostgreSQL `auto_explain` module, and run the
tool directly with the same flags and its URL:

```sh
cargo run --locked --release --example read-benchmark -- \
  --database-url 'postgres://postgres:password@localhost:5432/ledger_benchmark' \
  --seed 1 --repositories 1000 --attestations 20000 --repeats 20
```

Before it measures, the benchmark fills the rule result aggregates, commit
summaries and Rule Set versions seen from the seeded attestations and push
records with the backfill that `ledger` runs after start. It then replaces the year
before the fixture's epoch with a history for the reports: a status change of
every repository each week, an outcome change of every required Rule Set every
two weeks and a monitoring change of every tenth repository each month. The
reports read 400 days that end a month after that year, and the compliance,
violation and exemption reports also the last 30 of those days.

The generated policies look ahead: for a seed, a quarter of the assignments
announce a third stage dated 2099-01-01, and a third of the assignments whose
class lists repositories waive one of them with an expiry in 2098. Both shares
are fixed and drawn from the seed, so the summary timeline of those
repositories holds more than one row and the overview carries a next change.

Further flags set the bound policies (`--bindings`), assignments
(`--assignments`) and classes (`--classes`) per owner. With
`--timeout-seconds` a read that runs longer is cancelled and reported as
`over` instead of being timed. Run directly, the tool applies the
ledger migrations in a new schema and keeps that schema for inspection. The
same seed and volume settings produce the same records and timestamps. With
`--schema` and the name that an earlier run printed, the tool benchmarks that
schema again, with the same seed and volume settings, after it applies the
migrations and rebuilds the current state from the seeded facts, and skips the
seeding.
It first moves the seeded read times of the access rows and owner
administrators, which the reads honour only for 24 hours, so that a schema
seeded earlier is as fresh as right after seeding.
With `--setup-only` it seeds the schema and exits without measuring. The
fixture includes passing and failing checks, uncovered heads, repositories
without attestations, releases, three deployment targets, Rule Set
registrations and bindings, repository properties with history, and ten
versions of each bound policy with its classes, assignments and stages, whose
narrow classes put 5 to 10 Rule Sets on an average repository, and the
owners' binding events. Of every 50 attestations, 20 are checks of a commit and
30 are Git-hook runs without a commit: one of the busy repository, which is
the first of the fixture, and 29 of the other active repositories, which take
them six at a time. Push records link each repository's runs to new commits,
three commits of two runs per push, with the last push of a repository taking
the remaining runs, and move `refs/heads/main` from one push to the next. The
reads include the commit detail and the push records of the newest pushed
commit of the busy repository. Every repository lists viewer 1, who issues the timed
reads, has push access to every tenth repository and is an administrator of
every owner; the remaining access rows belong
to the other viewers and to further collaborators. The benchmark extends the
overview's heartbeat freshness window to cover the fixture's fixed timeline.

The tool measures all read API routes in process, including response
serialization. It uses the cockpit's page sizes and follows real cursors where
a first page is full. After one warm-up per request it reports the median and
nearest-rank p95 in milliseconds, the number of array elements in the response
as its entries, and the factor of the p95 to the budget of its request. A run
fails when a read returns no entries, apart from the overview filtered by one
outcome, whose entries depend on the fixture. The budgets are 100 ms for
ingest, 500 ms for the repository overview, 5 s for the reports, for now 15 s
for the violation and exemption reports with `all=true` or of a custom property
value across all owners, and 250 ms
for every other read. A factor above 1 is over budget. It replays the three reads
over budget with the highest medians, or with `--explain` every measured read, and prints PostgreSQL's plans with actual execution statistics and
buffer usage via `auto_explain`. It then times the writes that keep policy
state, the ingest of a check attestation with a passing result for each member
of its two bound Rule Sets, the change of a binding and the
registration of a policy version for the repositories of the first owner, in the
same way, and replays the slowest. Right after seeding it prints the storage
of the tables that the ingest writes, with their indexes and TOAST data, per
1,000 attestations. The benchmark runs on demand.
