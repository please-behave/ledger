use ledger::database;
use std::time::Duration;
use testcontainers::core::{ContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};

const PASSWORD: &str = "ledger";

pub struct Postgres {
    pub url: String,
    _container: ContainerAsync<GenericImage>,
}

pub async fn postgres() -> Postgres {
    let container = GenericImage::new("postgres", "17-alpine")
        .with_exposed_port(ContainerPort::Tcp(5432))
        .with_wait_for(WaitFor::message_on_stderr(
            "database system is ready to accept connections",
        ))
        .with_env_var("POSTGRES_PASSWORD", PASSWORD)
        .start()
        .await
        .expect("the throwaway PostgreSQL starts");
    let host = container
        .get_host()
        .await
        .expect("the container has a host");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("the container maps the PostgreSQL port");
    let url = format!("postgres://postgres:{PASSWORD}@{host}:{port}/postgres");
    wait_until_connectable(&url).await;
    Postgres {
        url,
        _container: container,
    }
}

async fn wait_until_connectable(url: &str) {
    for _ in 0..50 {
        if database::connect(url).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("the throwaway PostgreSQL does not accept connections");
}
