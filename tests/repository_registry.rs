mod support {
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use chrono::{DateTime, TimeDelta, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, http};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::migrated::{TestDatabase, migrated_pool, migrated_postgres};
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};

use tokio::net::TcpListener;

struct World {
    address: SocketAddr,
    pool: PgPool,
    start: DateTime<Utc>,
    _database: TestDatabase,
}

/// A name with its repository: the current name and the number of that one.
type Lead = (String, String, Option<i64>);

impl World {
    async fn start() -> Self {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        Self {
            address,
            pool,
            start: sync_now() - TimeDelta::minutes(20),
            _database: database,
        }
    }

    async fn sync(&self, minute: i64, repositories: &[(&str, Option<i64>)]) {
        let at = self.start + TimeDelta::minutes(minute);
        let inventory: Vec<Value> = repositories
            .iter()
            .map(|(name, number)| {
                let mut entry =
                    inventory_entry(name, false, &access("all", at, &[user(1, "pull", false)]));
                if let Some(number) = number {
                    entry["platform_id"] = json!(number);
                }
                entry
            })
            .collect();
        post_sync(self.address, "o/*", at, &inventory, &[]).await;
    }

    async fn record(&self, name: &str) {
        sqlx::query(
            "insert into commit_links (run_id, repository, sender, commit_sha)
             values (gen_random_uuid(), 'github.com/o/' || $1, 'ci', repeat('a', 40))",
        )
        .bind(name)
        .execute(&self.pool)
        .await
        .expect("write a record");
    }

    async fn leads(&self) -> Vec<Lead> {
        sqlx::query_as(
            "select split_part(n.name, '/', 3), split_part(r.name, '/', 3), r.platform_id
             from repository_names as n join repositories as r on r.id = n.repository_id
             order by n.name",
        )
        .fetch_all(&self.pool)
        .await
        .expect("read the names")
    }

    /// The received name of each record with the number of its repository.
    async fn records(&self) -> Vec<(String, Option<i64>)> {
        sqlx::query_as(
            "select split_part(l.repository, '/', 3), r.platform_id
             from commit_links as l left join repositories as r on r.id = l.repository_id
             order by l.id",
        )
        .fetch_all(&self.pool)
        .await
        .expect("read the records")
    }

    async fn repositories(&self) -> i64 {
        sqlx::query_scalar("select count(*) from repositories")
            .fetch_one(&self.pool)
            .await
            .expect("count the repositories")
    }
}

fn lead(name: &str, current: &str, number: impl Into<Option<i64>>) -> Lead {
    (name.to_owned(), current.to_owned(), number.into())
}

fn record(name: &str, number: i64) -> (String, Option<i64>) {
    (name.to_owned(), Some(number))
}

// @verifies REQ-0188: a repository known by its name alone is registered with its number, a rename keeps its identity, and records that arrived under the new name before the sync are merged.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repository_keeps_its_identity_and_records() {
    let world = World::start().await;
    world.record("before").await;
    assert_eq!(world.leads().await, [lead("before", "before", None)]);

    world.sync(1, &[("before", Some(7))]).await;
    world.record("after").await;
    world.sync(2, &[("after", Some(7))]).await;
    world.record("after").await;
    world.record("before").await;

    assert_eq!(
        world.leads().await,
        [lead("after", "after", 7), lead("before", "after", 7)]
    );
    assert_eq!(
        world.records().await,
        [
            record("before", 7),
            record("after", 7),
            record("after", 7),
            record("before", 7)
        ]
    );
    assert_eq!(world.repositories().await, 1);
}

// @verifies REQ-0188: a name that reappears with another number is another repository, and the earlier one keeps its records.
#[tokio::test(flavor = "multi_thread")]
async fn a_reused_name_leads_to_another_repository() {
    let world = World::start().await;
    world.sync(1, &[("shop", Some(7))]).await;
    world.record("shop").await;
    world.sync(2, &[]).await;
    world.sync(3, &[("shop", Some(8))]).await;
    world.record("shop").await;

    assert_eq!(world.leads().await, [lead("shop", "shop", 8)]);
    assert_eq!(
        world.records().await,
        [record("shop", 7), record("shop", 8)]
    );
}

// @verifies REQ-0188: two repositories that swap their names in one sync keep their identities.
#[tokio::test(flavor = "multi_thread")]
async fn repositories_that_swap_names_keep_their_identities() {
    let world = World::start().await;
    world
        .sync(1, &[("left", Some(7)), ("right", Some(8))])
        .await;
    world.record("left").await;
    world.record("right").await;
    world
        .sync(2, &[("left", Some(8)), ("right", Some(7))])
        .await;
    world.record("left").await;

    assert_eq!(
        world.leads().await,
        [lead("left", "left", 8), lead("right", "right", 7)]
    );
    assert_eq!(
        world.records().await,
        [record("left", 7), record("right", 8), record("left", 8)]
    );
}

// @verifies REQ-0188: a sync without numbers registers a name once, and a number reported later completes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_number_reported_later_completes_a_registered_repository() {
    let world = World::start().await;
    world.sync(1, &[("shop", None)]).await;
    world.sync(2, &[("shop", None)]).await;
    assert_eq!(world.leads().await, [lead("shop", "shop", None)]);
    world.sync(3, &[("shop", Some(7))]).await;
    world.sync(4, &[("shop", None)]).await;
    assert_eq!(world.leads().await, [lead("shop", "shop", 7)]);
    assert_eq!(world.repositories().await, 1);
}

// @verifies REQ-0188: a late sync of another scope with an earlier name does not rename the repository back.
#[tokio::test(flavor = "multi_thread")]
async fn a_sighting_older_than_the_name_does_not_change_it() {
    let world = World::start().await;
    world.sync(1, &[("before", Some(7))]).await;
    world.sync(3, &[("after", Some(7))]).await;
    let late = world.start + TimeDelta::minutes(2);
    let mut entry = inventory_entry("before", false, &access("all", late, &[]));
    entry["platform_id"] = json!(7);
    post_sync(world.address, "o/before", late, &[entry], &[]).await;

    assert_eq!(
        world.leads().await,
        [lead("after", "after", 7), lead("before", "after", 7)]
    );
}

// @verifies REQ-0188, REQ-0126: the backfill registers the inventory, deleted repositories included, and gives the records stored before the identities their repository.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_identifies_earlier_records() {
    let world = World::start().await;
    world.sync(1, &[("before", Some(7)), ("gone", None)]).await;
    world.sync(2, &[("after", Some(7))]).await;
    for name in ["before", "after", "gone", "unknown"] {
        world.record(name).await;
    }
    sqlx::raw_sql(
        "update commit_links set repository_id = null;
         truncate repositories, repository_names",
    )
    .execute(&world.pool)
    .await
    .expect("forget the identities");

    backfill::run_pending(&world.pool, &OverviewConfig::default())
        .await
        .expect("run the backfills");

    assert_eq!(
        world.leads().await,
        [
            lead("after", "after", 7),
            lead("before", "after", 7),
            lead("gone", "gone", None),
            lead("unknown", "unknown", None)
        ]
    );
    let verified: Vec<(String, bool)> = sqlx::query_as(
        "select split_part(name, '/', 3), platform is not null from repositories order by name",
    )
    .fetch_all(&world.pool)
    .await
    .expect("read the repositories");
    assert_eq!(
        verified,
        [("after", true), ("gone", true), ("unknown", false)]
            .map(|(name, verified)| (name.to_owned(), verified))
    );
    let missing: i64 =
        sqlx::query_scalar("select count(*) from commit_links where repository_id is null")
            .fetch_one(&world.pool)
            .await
            .expect("count the records without a repository");
    assert_eq!(missing, 0);
}

// @verifies REQ-0188: a record that arrives while its name moves goes to the repository the name leads to afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn records_that_arrive_during_a_rename_are_not_lost() {
    let world = World::start().await;
    world.sync(1, &[("before", Some(7))]).await;
    world.record("after").await;
    let records = async {
        for _ in 0..40 {
            world.record("after").await;
        }
    };
    let rename = world.sync(2, &[("after", Some(7))]);
    tokio::join!(records, rename);

    assert_eq!(world.repositories().await, 1);
    assert!(
        world
            .records()
            .await
            .iter()
            .all(|(_, number)| *number == Some(7))
    );
}
