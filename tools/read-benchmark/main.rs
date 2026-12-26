mod dataset;
#[path = "../../tests/support/kept_requirements.rs"]
mod kept_requirements;
#[path = "../../tests/support/normalized_policies.rs"]
mod normalized_policies;
mod reads;
#[path = "../../tests/support/rebuilt_current_state.rs"]
mod rebuilt_current_state;
mod writes;

use anyhow::{Context, Result};
use axum::http::StatusCode;
use chrono::{TimeDelta, Utc};
use clap::Parser;
use dataset::{Dataset, Scale};
use ledger::{backfill, config::OverviewConfig, database, http, repository_days};
use sqlx::{
    AssertSqlSafe, Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt};
use uuid::Uuid;

#[derive(Parser)]
#[command(about = "Seed and benchmark the ledger reads in a new PostgreSQL schema")]
struct Args {
    /// PostgreSQL URL for a disposable database, using a role that can load `auto_explain`.
    #[arg(long, required_unless_present = "print_profile")]
    database_url: Option<String>,
    /// Benchmark an already seeded schema of an earlier run instead of creating and seeding one.
    /// The volumes and the seed must be those of the run that seeded it. The migrations and the
    /// rebuild of the current state still run.
    #[arg(long, value_parser = benchmark_schema)]
    schema: Option<String>,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    #[command(flatten)]
    volumes: Volumes,
    #[arg(long, default_value = "20")]
    repeats: NonZeroU32,
    /// Cancels a read that runs longer and reports it as over budget instead of timing it.
    #[arg(long)]
    timeout_seconds: Option<NonZeroU32>,
    /// Measures only the reads of this route path, such as `/v1/policy-bindings/summary`, and no
    /// writes. Repeat it for several routes.
    #[arg(long = "read", value_name = "PATH")]
    reads: Vec<String>,
    /// Seeds the schema and exits without measuring.
    #[arg(long)]
    setup_only: bool,
    /// Replays every measured read once with `auto_explain` instead of only the slowest reads over
    /// budget.
    #[arg(long)]
    explain: bool,
    /// Prints the seed and volumes as flags, defaults included, and exits.
    #[arg(long)]
    print_profile: bool,
}

#[derive(clap::Args)]
struct Volumes {
    /// Selects the volumes of the scale profile instead of the default ones. A volume flag
    /// overrides that one volume.
    #[arg(long)]
    scale: bool,
    #[arg(long, value_parser = at_least_one())]
    repositories: Option<u32>,
    #[arg(long, value_parser = at_least_one())]
    attestations: Option<u32>,
    /// Owners that share the repositories evenly.
    #[arg(long, value_parser = at_least_one())]
    owners: Option<u32>,
    /// Viewers 1 to N. Viewer 1 is listed on every repository and issues the timed reads.
    #[arg(long, value_parser = at_least_one())]
    viewers: Option<u32>,
    /// Access rows per repository, the listed viewers included.
    #[arg(long, value_parser = at_least_one())]
    access_per_repository: Option<u32>,
    /// Bound policies per owner.
    #[arg(long, value_parser = at_least_one())]
    bindings: Option<u32>,
    /// Policy assignments per owner.
    #[arg(long, value_parser = at_least_one())]
    assignments: Option<u32>,
    /// Policy classes per owner.
    #[arg(long, value_parser = at_least_one())]
    classes: Option<u32>,
    /// Results per attestation, half from each of its two Rule Sets.
    #[arg(long, value_parser = at_least_one())]
    results: Option<u32>,
}

const OVERVIEW_BUDGET: Duration = Duration::from_millis(500);
const REPORT_BUDGET: Duration = Duration::from_secs(5);
/// The budget of ledger:REQ-0181 for the overview with an addition made on request.
const OVERVIEW_ADDITION_BUDGET: Duration = Duration::from_secs(5);
const OVERVIEW_ADDITIONS: [&str; 2] = [
    "/v1/repositories/overview?verdict=",
    "/v1/repositories/overview?policy_changes=",
];
/// The budget of ledger:REQ-0159 for the read of where a rule failed, which reads the rule's daily
/// results spread over the whole table without an index over them per rule and day.
const RULE_FAILURES_BUDGET: Duration = Duration::from_secs(2);
/// The interim budget of ledger:REQ-0158 for the violation and exemption reports of every visible
/// repository and of the gold tier of every owner, which read the intervals of tens of thousands of
/// series across the fleet, until the ledger keeps daily counts for them.
const FLEET_INTERVAL_REPORT_BUDGET: Duration = Duration::from_secs(15);
const FLEET_INTERVAL_REPORTS: [&str; 4] = [
    "/v1/reports/violations?all=true&",
    "/v1/reports/exemptions?all=true&",
    "/v1/reports/violations?property=tier&value=gold&",
    "/v1/reports/exemptions?property=tier&value=gold&",
];
const READ_BUDGET: Duration = Duration::from_millis(250);
/// The budget of ledger:REQ-0160 for the latest releases and the release history with the verdict.
const RELEASE_VERDICT_BUDGET: Duration = Duration::from_secs(1);

/// The budget of ledger:REQ-0063, REQ-0157, REQ-0158, REQ-0159 and REQ-0181 for a read: the repository overview, the read of where a rule
/// failed and the reports have their own.
fn read_budget(uri: &str) -> Duration {
    if OVERVIEW_ADDITIONS
        .iter()
        .any(|addition| uri.starts_with(addition))
    {
        OVERVIEW_ADDITION_BUDGET
    } else if uri.starts_with("/v1/repositories/overview") {
        OVERVIEW_BUDGET
    } else if uri.starts_with("/v1/rules/failures") {
        RULE_FAILURES_BUDGET
    } else if FLEET_INTERVAL_REPORTS
        .iter()
        .any(|report| uri.starts_with(report))
    {
        FLEET_INTERVAL_REPORT_BUDGET
    } else if uri.starts_with("/v1/reports/") {
        REPORT_BUDGET
    } else if uri.starts_with("/v1/releases") && uri.contains("verdict=true") {
        RELEASE_VERDICT_BUDGET
    } else {
        READ_BUDGET
    }
}

/// The p95 as a multiple of its budget, or a dash for an operation without one.
fn budget_factor(p95: Duration, budget: Option<Duration>) -> String {
    budget.map_or_else(
        || "-".to_owned(),
        |budget| format!("{:.2}", p95.as_secs_f64() / budget.as_secs_f64()),
    )
}

fn at_least_one() -> clap::builder::RangedI64ValueParser<u32> {
    clap::value_parser!(u32).range(1..)
}

impl Volumes {
    fn scale(&self) -> Scale {
        let base = if self.scale {
            Scale::PROFILE
        } else {
            Scale::DEFAULT
        };
        Scale {
            repositories: self.repositories.unwrap_or(base.repositories),
            attestations: self.attestations.unwrap_or(base.attestations),
            owners: self.owners.unwrap_or(base.owners),
            viewers: self.viewers.unwrap_or(base.viewers),
            access_per_repository: self
                .access_per_repository
                .unwrap_or(base.access_per_repository),
            bindings_per_owner: self.bindings.unwrap_or(base.bindings_per_owner),
            assignments_per_owner: self.assignments.unwrap_or(base.assignments_per_owner),
            classes_per_owner: self.classes.unwrap_or(base.classes_per_owner),
            results_per_attestation: self.results.unwrap_or(base.results_per_attestation),
        }
    }
}

impl Args {
    /// The flags that determine the seeded data, each with its value, in a fixed order.
    fn profile(&self) -> String {
        let volumes = self.volumes.scale();
        format!(
            "--seed {} --repositories {} --attestations {} --results {} --owners {} --viewers {} \
             --access-per-repository {} --bindings {} --assignments {} --classes {}",
            self.seed,
            volumes.repositories,
            volumes.attestations,
            volumes.results_per_attestation,
            volumes.owners,
            volumes.viewers,
            volumes.access_per_repository,
            volumes.bindings_per_owner,
            volumes.assignments_per_owner,
            volumes.classes_per_owner,
        )
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let scale = args.volumes.scale();
    scale.validate().map_err(anyhow::Error::msg)?;
    if args.print_profile {
        println!("{}", args.profile());
        return Ok(());
    }
    let options: PgConnectOptions = args
        .database_url
        .as_deref()
        .context("--database-url is required")?
        .parse()
        .context("invalid PostgreSQL URL")?;
    let mut setup = PgConnection::connect_with(&options)
        .await
        .context("cannot connect to PostgreSQL")?;
    // Check profiling support before creating anything in the database.
    sqlx::query("load 'auto_explain'")
        .execute(&mut setup)
        .await
        .context("the connection role must be allowed to load PostgreSQL auto_explain")?;
    let schema = if let Some(schema) = &args.schema {
        schema.clone()
    } else {
        let schema = format!("ledger_benchmark_{}", Uuid::now_v7().simple());
        sqlx::query(AssertSqlSafe(format!("create schema {schema}")))
            .execute(&mut setup)
            .await
            .context("cannot create the benchmark schema")?;
        schema
    };
    setup.close().await?;
    println!("Benchmark schema: {schema}");

    // Keep one session for both the timed reads and the profiled replay.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .after_connect(|connection, _| {
            Box::pin(async move {
                database::configure_connection(connection).await?;
                sqlx::query("load 'auto_explain'")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(options.options([("search_path", schema.as_str()), ("timezone", "UTC")]))
        .await?;
    database::migrate(&pool).await?;

    let data = Dataset::generate(args.seed, &scale);
    if args.schema.is_none() {
        seed_schema(&pool, &data, &scale).await?;
    } else {
        refresh_read_times(&pool).await?;
    }
    let normalized = normalized_policies::normalize_policy_states(&pool).await?;
    seed_policy_period_releases(&pool).await?;
    rebuilt_current_state::rebuild_current_state(&pool).await?;
    backfill::run_pending(&pool, &OverviewConfig::default()).await?;
    kept_requirements::keep_policy_requirements(&pool).await?;
    seed_report_history(&pool).await?;
    keep_repository_days(&pool).await?;
    analyze(&pool).await?;
    println!(
        "Seed {}: {} repositories of {} owners, {} check attestations and {} Git-hook runs \
         with {} results, {} pushes linking the runs, {} viewers with {} access rows per \
         repository, {} policies with {normalized} normalized registrations",
        args.seed,
        data.repositories.len(),
        scale.owners,
        data.attestations.len(),
        data.hook_runs.len(),
        scale.results_per_attestation,
        data.pushes.len(),
        scale.viewers,
        scale.access_per_repository,
        data.policies.len(),
    );
    report_storage(&pool).await?;
    if args.setup_only {
        return Ok(());
    }

    if let Some(seconds) = args.timeout_seconds {
        sqlx::query(AssertSqlSafe(format!(
            "set statement_timeout = '{seconds}s'"
        )))
        .execute(&pool)
        .await?;
    }
    // Keep the fixed fixture heartbeat fresh for this run while retaining the normal grace period.
    let heartbeat_staleness =
        (Utc::now() - dataset::epoch()).max(TimeDelta::zero()) + TimeDelta::hours(1);
    let router = http::router_with_overview_config(
        pool.clone(),
        OverviewConfig::default().with_heartbeat_staleness(heartbeat_staleness),
    );
    let sample = data
        .attestations
        .last()
        .context("the fixture has no attestations")?;
    let policy = data
        .policies
        .first()
        .context("the fixture has no policies")?;
    let cases = select_reads(
        reads::cases(&router, sample, data.busy_commit(), policy).await?,
        &args.reads,
    )?;
    let (measured, over_budget) = measure(&router, cases, &args).await?;
    let writes = if args.reads.is_empty() {
        write_operations(&router, &data, policy, &args).await?
    } else {
        Vec::new()
    };

    enable_explain(&pool).await?;
    let replayed = if args.explain {
        measured
    } else {
        slowest(over_budget)
    };
    for uri in &replayed {
        println!("\nEXPLAIN (ANALYZE, BUFFERS) via auto_explain: GET {uri}");
        reads::get(&router, uri).await?;
    }
    if let Some((_, operation)) = writes.into_iter().max_by_key(|(median, _)| *median) {
        println!(
            "\nEXPLAIN (ANALYZE, BUFFERS) via auto_explain: {}",
            operation.label
        );
        for (route, body) in &operation.requests[..1] {
            writes::send(&router, route, body).await?;
        }
    }
    Ok(())
}

/// Enables PostgreSQL's EXPLAIN (ANALYZE, BUFFERS) instrumentation, only for the replay, and prints
/// the plans it logs.
async fn enable_explain(pool: &PgPool) -> Result<()> {
    sqlx::raw_sql(
        "set auto_explain.log_analyze = on; set auto_explain.log_buffers = on; \
         set auto_explain.log_level = notice; set client_min_messages = notice; \
         set auto_explain.log_min_duration = 0",
    )
    .execute(pool)
    .await?;
    let notices = tracing_subscriber::fmt::layer()
        .without_time()
        .with_level(false)
        .with_target(false)
        .with_ansi(false)
        .with_writer(std::io::stdout);
    let subscriber = tracing_subscriber::registry()
        .with(notices)
        .with(filter_fn(|metadata| {
            metadata.target() == "sqlx::postgres::notice"
        }));
    tracing::subscriber::set_global_default(subscriber)?;
    Ok(())
}

/// The three reads over budget with the highest medians.
fn slowest(mut over_budget: Vec<(Duration, String)>) -> Vec<String> {
    over_budget
        .sort_unstable_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    over_budget
        .into_iter()
        .take(3)
        .map(|(_, uri)| uri)
        .collect()
}

/// The tables that the ingest of an attestation writes to, apart from the small ones.
const INGEST_TABLES: [&str; 5] = [
    "attestations",
    "attestation_results",
    "rule_result_days",
    "rule_result_totals",
    "repository_state_intervals",
];

/// Prints the storage of the ingest tables, with their indexes and TOAST data, per 1,000
/// attestations of the seeded schema, which the growth estimates of the retention decision use.
async fn report_storage(pool: &PgPool) -> Result<()> {
    let attestations: i64 = sqlx::query_scalar("select count(*) from attestations")
        .fetch_one(pool)
        .await?;
    anyhow::ensure!(attestations > 0, "the fixture has no attestations");
    println!(
        "\nStorage per 1,000 attestations ({attestations} attestations), including indexes\n\
         Total kB  Indexes kB      Rows  Table"
    );
    let mut total = 0.0;
    let mut indexes_total = 0.0;
    for table in INGEST_TABLES {
        let (size, indexes, rows): (f64, f64, i64) = sqlx::query_as(AssertSqlSafe(format!(
            "select pg_total_relation_size('{table}')::float8 / 1024 * 1000 / $1, \
             pg_indexes_size('{table}')::float8 / 1024 * 1000 / $1, (select count(*) from {table})"
        )))
        .bind(attestations)
        .fetch_one(pool)
        .await?;
        total += size;
        indexes_total += indexes;
        println!("{size:8.1}  {indexes:10.1}  {rows:>8}  {table}");
    }
    println!("{total:8.1}  {indexes_total:10.1}  {:>8}  all of them", "");
    Ok(())
}

/// The reads whose route path is one of the named paths, or all reads when none is named.
fn select_reads(cases: Vec<String>, paths: &[String]) -> Result<Vec<String>> {
    let path = |uri: &str| uri.split_once('?').map_or(uri, |(path, _)| path).to_owned();
    let routes: Vec<String> = cases.iter().map(|uri| path(uri)).collect();
    if let Some(unknown) = paths.iter().find(|name| !routes.contains(name)) {
        let mut known = routes.clone();
        known.sort_unstable();
        known.dedup();
        anyhow::bail!(
            "no read has the route {unknown}; the reads are {}",
            known.join(", ")
        );
    }
    if paths.is_empty() {
        return Ok(cases);
    }
    Ok(cases
        .into_iter()
        .filter(|uri| paths.contains(&path(uri)))
        .collect())
}

/// Times each request of the writes after one warm-up, as the reads are, and returns the median of
/// each operation with its requests for the replay of the slowest.
async fn write_operations(
    router: &axum::Router,
    data: &Dataset,
    bound: &dataset::Policy,
    args: &Args,
) -> Result<Vec<(Duration, writes::Operation)>> {
    println!(
        "\nMedian ms     p95 ms  Budget x  Write ({} timed requests after warm-up)",
        args.repeats
    );
    let mut timings = Vec::new();
    for operation in writes::operations(
        data,
        bound,
        args.volumes.scale().results_per_attestation,
        args.repeats.get() as usize,
    ) {
        let mut requests = operation.requests.iter();
        let Some((route, body)) = requests.next() else {
            continue;
        };
        if let Err(error) = writes::send(router, route, body).await {
            let Some(limit) = args.timeout_seconds else {
                return Err(error);
            };
            println!(
                "{:>9}  {:>9}  {:>8}  {}  ({error:#}; cancelled after {limit} s)",
                "over", "over", "over", operation.label
            );
            continue;
        }
        let mut samples = Vec::new();
        for (route, body) in requests {
            let start = Instant::now();
            writes::send(router, route, body).await?;
            samples.push(start.elapsed());
        }
        let (median, p95) = summarize(&mut samples);
        println!(
            "{:9.3}  {:9.3}  {:>8}  {}",
            milliseconds(median),
            milliseconds(p95),
            budget_factor(p95, operation.budget),
            operation.label
        );
        timings.push((median, operation));
    }
    Ok(timings)
}

/// Times the reads and returns those it measured, without the cancelled ones, and those over
/// budget with their medians.
async fn measure(
    router: &axum::Router,
    cases: Vec<String>,
    args: &Args,
) -> Result<(Vec<String>, Vec<(Duration, String)>)> {
    let mut measured = Vec::new();
    let mut over_budget = Vec::new();
    println!(
        "Median ms     p95 ms  Budget x  Entries  Read ({} timed requests after warm-up)",
        args.repeats
    );
    for uri in cases {
        let (status, body) = reads::fetch(router, &uri).await?;
        if let Some(limit) = args.timeout_seconds
            && status == StatusCode::SERVICE_UNAVAILABLE
        {
            println!(
                "{:>9}  {:>9}  {:>8}  {:>7}  {uri}  (cancelled after {limit} s)",
                "over", "over", "over", "-"
            );
            continue;
        }
        anyhow::ensure!(status.is_success(), "GET {uri} returned {status}");
        let entries = reads::entries(&serde_json::from_slice(&body)?);
        anyhow::ensure!(
            entries > 0 || reads::may_be_empty(&uri),
            "GET {uri} returned no entries, so the run measures nothing; viewer 1 must see the \
             seeded repositories, whose access rows the reads honour only for 24 hours"
        );
        let mut samples = Vec::with_capacity(args.repeats.get() as usize);
        for _ in 0..args.repeats.get() {
            let start = Instant::now();
            reads::get(router, &uri).await?;
            samples.push(start.elapsed());
        }
        let (median, p95) = summarize(&mut samples);
        let budget = read_budget(&uri);
        println!(
            "{:9.3}  {:9.3}  {:>8}  {entries:>7}  {uri}",
            milliseconds(median),
            milliseconds(p95),
            budget_factor(p95, Some(budget))
        );
        if p95 > budget {
            over_budget.push((median, uri.clone()));
        }
        measured.push(uri);
    }

    Ok((measured, over_budget))
}

fn summarize(samples: &mut [Duration]) -> (Duration, Duration) {
    samples.sort_unstable();
    let count = samples.len();
    let middle = count / 2;
    let median = if count.is_multiple_of(2) {
        let lower = samples[middle - 1];
        lower + samples[middle].abs_diff(lower) / 2
    } else {
        samples[middle]
    };
    let p95 = samples[count.saturating_mul(95).div_ceil(100) - 1];
    (median, p95)
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

async fn seed_schema(pool: &PgPool, data: &Dataset, scale: &Scale) -> Result<()> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "create temporary table fixture on commit drop as
         select $1::jsonb as data, $2::timestamptz as epoch, $3::int as set_members,
                $4::int as viewers, $5::int as access_per_repository",
    )
    .bind(sqlx::types::Json(&data))
    .bind(dataset::epoch())
    .bind(i32::try_from(scale.set_members())?)
    .bind(i32::try_from(scale.viewers)?)
    .bind(i32::try_from(scale.access_per_repository)?)
    .execute(&mut *transaction)
    .await?;
    sqlx::raw_sql(include_str!("seed.sql"))
        .execute(&mut *transaction)
        .await
        .context("cannot seed the benchmark schema")?;
    transaction.commit().await?;
    Ok(())
}

/// Replaces the year of history before the fixture's epoch that the reports read: a status change
/// of each repository every week, an outcome change of each required Rule Set every two weeks and a
/// monitoring change of every tenth repository every month, each drawn from the repository, so
/// that a run with the same seed and volumes reads the same history. The intervals that the
/// rebuild recorded now follow it.
async fn seed_report_history(pool: &PgPool) -> Result<()> {
    sqlx::query(
        "with removed as (
             delete from repository_state_intervals where valid_from < $1
         ), status as (
             insert into repository_state_intervals
                 (repository_id, dimension, outcome, step, valid_from)
             select r.id, 'status', o.outcome, o.step,
                    $1 - interval '365 days' + w * interval '7 days'
                        + (abs(hashtext(r.name)) % 168) * interval '1 hour'
             from repositories as r
             cross join generate_series(0, 51) as w
             cross join lateral (
                 select (array['current:PASS', 'pending:PASS', 'overdue:FAIL', 'current:FAIL',
                               'unknown', 'current:ERROR'])[1 + (w + abs(hashtext(r.name))) % 6]
                            as outcome
             ) as drawn
             cross join lateral (
                 select drawn.outcome, case when drawn.outcome like 'overdue:%' then 1 end as step
             ) as o
         ), monitoring as (
             insert into repository_monitoring_events
                 (repository_id, repository, event, mode, note, actor_id, actor_name, occurred_at)
             select r.id, r.name, case when m % 3 = 2 then 'clear' else 'set' end,
                    case m % 3 when 0 then 'lenient' when 1 then 'ignored' end,
                    case when m % 3 <> 2 then 'Benchmark exemption.' end, '1', 'Benchmark',
                    $1 - interval '365 days' + m * interval '30 days'
             from repositories as r
             cross join generate_series(0, 11) as m
             where abs(hashtext(r.name)) % 10 = 0
               and not exists (select 1 from repository_monitoring_events as e
                               where e.repository_id = r.id and e.occurred_at < $1)
         )
         insert into repository_state_intervals
             (repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome,
              valid_from)
         select q.repository_id, 'rule_set', q.rule_set_source, q.rule_set_path, q.rule_set_id,
                (array['met', 'failing', 'met', 'outdated', 'waived', 'no_evidence', 'missing'])
                    [1 + (w + abs(hashtext(r.name || q.rule_set_id))) % 7],
                $1 - interval '365 days' + w * interval '14 days'
                    + (abs(hashtext(r.name || q.rule_set_id)) % 336) * interval '1 hour'
         from repository_policy_requirements as q
         join repositories as r on r.id = q.repository_id
         cross join generate_series(0, 25) as w",
    )
    .bind(dataset::epoch())
    .execute(pool)
    .await
    .context("cannot seed the report history")?;
    Ok(())
}

/// Three releases of every repository with check attestations within the 34 days after the
/// fixture's epoch, when its policies are in force, each of the commit of one of its check
/// attestations, so that their verdicts evaluate what was required. The archive of a seeded schema
/// predates these releases, so they are added after every restore.
async fn seed_policy_period_releases(pool: &PgPool) -> Result<()> {
    sqlx::query(
        "with checks as (
             select repository_id, repository, commit_sha,
                    row_number() over (partition by repository_id order by id) - 1 as n,
                    count(*) over (partition by repository_id) as commits
             from attestations
             where execution_points @> array['check'] and commit_sha is not null
         )
         insert into release_facts
             (repository_id, repository, version, commit_sha, sender, auth_method, received_at)
         select c.repository_id, c.repository, 'v9.' || k || '.0', c.commit_sha, 'benchmark', 'github_oidc',
                $1 + (1 + (abs(hashtext(c.repository)) + k * 11) % 34) * interval '1 day'
                   + (abs(hashtext(c.repository || k)) % 1440) * interval '1 minute'
         from generate_series(0, 2) as k
         join checks as c on c.n = k % c.commits
         on conflict (repository_id, version) do nothing",
    )
    .bind(dataset::epoch())
    .execute(pool)
    .await
    .context("cannot seed the releases of the policy period")?;
    Ok(())
}

/// Closes the days of the report history and backfills the days before the first close, as a
/// started ledger does, and prints how long each took.
async fn keep_repository_days(pool: &PgPool) -> Result<()> {
    let started = Instant::now();
    repository_days::close_at(pool, Utc::now()).await?;
    let closed = started.elapsed();
    let started = Instant::now();
    backfill::run_pending(pool, &OverviewConfig::default()).await?;
    println!(
        "Kept the end-of-day state: close {} ms, backfill {} ms",
        closed.as_millis(),
        started.elapsed().as_millis()
    );
    Ok(())
}

/// Analyzes the fixture's tables without touching other schemas.
async fn analyze(pool: &PgPool) -> Result<()> {
    sqlx::raw_sql(
        "analyze attestations, attestation_results, repository_current_attestations, repository_current_releases, \
         repository_current_deployments, repository_current_heads, repository_current_evidenced_heads, repository_current_observation_gaps, \
         repository_current_rule_set_completeness, repository_policy_requirements, \
         repository_policy_requirement_stages, repository_policy_summaries, repository_state_intervals, repository_monitoring_events, repository_days, rule_result_days, rule_result_totals, rule_registrations, rule_set_registrations, \
         policy_states, policy_state_classes, policy_state_class_values, policy_state_assignments, \
         policy_state_assignment_classes, policy_state_assignment_stages, policy_state_waivers, \
         repository_policy_waivers, policy_binding_events, \
         repositories, repository_names, release_facts, deployment_events, deployment_targets, repository_inventory, \
         repository_access, repository_access_users, repository_properties, \
         repository_property_history, repository_head_observations, collector_heartbeats, \
         owner_administrators, owner_administrator_users, commit_links, pushes, \
         push_ref_updates, push_commits",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Moves the read times of the access rows and owner administrators, which the reads honour only
/// for 24 hours, by the age of the newest one, so that a schema seeded earlier is as fresh as right
/// after seeding.
async fn refresh_read_times(pool: &PgPool) -> Result<()> {
    sqlx::raw_sql(
        "with shift as (
             select now() - max(read_at) as age
             from (select read_at from repository_access
                   union all select read_at from owner_administrators) seeded
         ),
         access as (
             update repository_access set read_at = read_at + shift.age from shift returning 1
         )
         update owner_administrators set read_at = read_at + shift.age from shift",
    )
    .execute(pool)
    .await
    .context("cannot refresh the read times of the seeded schema")?;
    sqlx::raw_sql("vacuum repository_access, owner_administrators")
        .execute(pool)
        .await?;
    Ok(())
}

/// The name of a schema that the benchmark created, so that it is safe to use as a search path.
fn benchmark_schema(value: &str) -> Result<String, String> {
    let digits = value.strip_prefix("ledger_benchmark_").unwrap_or_default();
    if digits.len() == 32 && digits.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(value.to_owned())
    } else {
        Err(
            "expected the name printed by an earlier run, ledger_benchmark_ and 32 hex digits"
                .to_owned(),
        )
    }
}
