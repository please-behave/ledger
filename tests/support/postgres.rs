use ledger::database;
use std::time::Duration;
use testcontainers::core::{ContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};

const PASSWORD: &str = "ledger";
const START_ATTEMPTS: u32 = 3;
// A loaded machine needs up to a minute, a fast start returns at once.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Postgres {
    pub url: String,
    _container: ContainerAsync<GenericImage>,
}

// Docker occasionally does not forward the port of a running container; only a new container helps.
pub async fn postgres() -> Postgres {
    for _ in 0..START_ATTEMPTS {
        let postgres = start_postgres().await;
        if is_connectable(&postgres.url).await {
            return postgres;
        }
        eprintln!("the throwaway PostgreSQL does not accept connections, starting another");
    }
    panic!("no throwaway PostgreSQL accepts connections");
}

async fn start_postgres() -> Postgres {
    let container = start_container().await;
    let host = container
        .get_host()
        .await
        .expect("the container has a host");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("the container maps the PostgreSQL port");
    let url = format!("postgres://postgres:{PASSWORD}@{host}:{port}/postgres");
    Postgres {
        url,
        _container: container,
    }
}

// Concurrent tests pull the image at once; on a cold runner a pull occasionally aborts mid-stream.
async fn start_container() -> ContainerAsync<GenericImage> {
    let mut attempts_left = START_ATTEMPTS;
    loop {
        // The official image from the ECR Public mirror: Docker Hub rejects anonymous pulls from shared CI runners.
        let started = GenericImage::new("public.ecr.aws/docker/library/postgres", "17-alpine")
            .with_exposed_port(ContainerPort::Tcp(5432))
            .with_wait_for(WaitFor::message_on_stderr(
                "database system is ready to accept connections",
            ))
            .with_env_var("POSTGRES_PASSWORD", PASSWORD)
            .with_cmd(["postgres", "-c", "max_connections=500"])
            .start()
            .await;
        match started {
            Ok(container) => return container,
            Err(error) if attempts_left > 1 => {
                eprintln!("the throwaway PostgreSQL did not start, retrying: {error}");
                attempts_left -= 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(error) => panic!("the throwaway PostgreSQL starts: {error}"),
        }
    }
}

async fn is_connectable(url: &str) -> bool {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        while database::connect(url).await.is_err() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .is_ok()
}
