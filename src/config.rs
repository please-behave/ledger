use anyhow::{Context, Result, bail, ensure};
use chrono::TimeDelta;
use std::env::VarError;
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

const DATABASE_URL: &str = "LEDGER_DATABASE_URL";
const LISTEN_ADDRESS: &str = "LEDGER_LISTEN_ADDRESS";
const DEFAULT_LISTEN_ADDRESS: &str = "0.0.0.0:8080";
const HEARTBEAT_STALE_SECONDS: &str = "LEDGER_OVERVIEW_HEARTBEAT_STALE_SECONDS";
const GRACE_SECONDS: &str = "LEDGER_OVERVIEW_GRACE_SECONDS";
const OVERDUE_STEP_SECONDS: &str = "LEDGER_OVERVIEW_OVERDUE_STEP_SECONDS";
const ACCESS_MAX_AGE_SECONDS: &str = "LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS";
pub(crate) const TIME_ZONE: &str = "LEDGER_TIME_ZONE";
const LOG: &str = "LEDGER_LOG";
const DEFAULT_LOG: &str = "info";

pub fn database_url() -> Result<String> {
    optional_env(DATABASE_URL)?.with_context(|| format!("{DATABASE_URL} must be set"))
}

pub fn listen_address() -> Result<SocketAddr> {
    let value = optional_env(LISTEN_ADDRESS)?.unwrap_or_else(|| DEFAULT_LISTEN_ADDRESS.into());
    value.parse().with_context(|| {
        format!("{LISTEN_ADDRESS} must be an address such as {DEFAULT_LISTEN_ADDRESS}")
    })
}

pub fn log_filter() -> Result<EnvFilter> {
    let value = optional_env(LOG)?.unwrap_or_else(|| DEFAULT_LOG.into());
    EnvFilter::builder()
        .parse(&value)
        .with_context(|| format!("{LOG} must be a tracing filter directive such as {DEFAULT_LOG}"))
}

#[must_use]
pub fn default_log_filter() -> EnvFilter {
    EnvFilter::new(DEFAULT_LOG)
}

/// The time zone whose calendar days the ledger computes, compares and accepts.
#[derive(Clone, PartialEq, Eq)]
pub struct TimeZone(String);

impl Default for TimeZone {
    fn default() -> Self {
        Self::named("UTC")
    }
}

impl TimeZone {
    #[must_use]
    pub fn named(name: &str) -> Self {
        Self(name.to_owned())
    }

    pub fn from_env() -> Result<Self> {
        Ok(optional_env(TIME_ZONE)?.map_or_else(Self::default, Self))
    }

    pub(crate) fn name(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub struct OverviewConfig {
    pub(crate) heartbeat_staleness: TimeDelta,
    pub(crate) grace_seconds: i64,
    pub(crate) overdue_step_seconds: Vec<i64>,
}

impl Default for OverviewConfig {
    fn default() -> Self {
        Self {
            heartbeat_staleness: TimeDelta::hours(1),
            grace_seconds: 3600,
            overdue_step_seconds: vec![0, 86_400, 259_200, 604_800],
        }
    }
}

impl OverviewConfig {
    #[must_use]
    pub fn with_heartbeat_staleness(mut self, duration: TimeDelta) -> Self {
        self.heartbeat_staleness = duration;
        self
    }

    pub fn from_env() -> Result<Self> {
        let mut config = Self::default();
        if let Some(value) = optional_env(HEARTBEAT_STALE_SECONDS)? {
            let threshold = seconds(&value, HEARTBEAT_STALE_SECONDS)?;
            config.heartbeat_staleness = TimeDelta::try_seconds(threshold)
                .filter(|duration| *duration > TimeDelta::zero())
                .with_context(|| {
                    format!("{HEARTBEAT_STALE_SECONDS} must be a positive duration")
                })?;
        }
        if let Some(value) = optional_env(GRACE_SECONDS)? {
            config.grace_seconds = seconds(&value, GRACE_SECONDS)?;
        }
        if let Some(value) = optional_env(OVERDUE_STEP_SECONDS)? {
            config.overdue_step_seconds = value
                .split(',')
                .map(|step| seconds(step, OVERDUE_STEP_SECONDS))
                .collect::<Result<_>>()?;
            ensure!(
                config.overdue_step_seconds.first() == Some(&0)
                    && config
                        .overdue_step_seconds
                        .is_sorted_by(|left, right| left < right),
                "{OVERDUE_STEP_SECONDS} must start at zero and strictly increase"
            );
        }
        Ok(config)
    }
}

#[derive(Clone)]
pub struct ViewerConfig {
    pub(crate) access_max_age: TimeDelta,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            access_max_age: TimeDelta::hours(24),
        }
    }
}

impl ViewerConfig {
    pub fn from_env() -> Result<Self> {
        let mut config = Self::default();
        if let Some(value) = optional_env(ACCESS_MAX_AGE_SECONDS)? {
            config.access_max_age =
                TimeDelta::try_seconds(seconds(&value, ACCESS_MAX_AGE_SECONDS)?)
                    .filter(|duration| *duration > TimeDelta::zero())
                    .with_context(|| {
                        format!("{ACCESS_MAX_AGE_SECONDS} must be a positive duration")
                    })?;
        }
        Ok(config)
    }
}

#[derive(Clone)]
pub struct PolicyLimits {
    pub(crate) policies: usize,
    pub(crate) classes: usize,
    pub(crate) assignments: usize,
    pub(crate) stages: usize,
    pub(crate) repositories: usize,
    pub(crate) waivers: usize,
    pub(crate) bindings_per_owner: usize,
}

impl Default for PolicyLimits {
    fn default() -> Self {
        Self {
            policies: 100,
            classes: 100,
            assignments: 100,
            stages: 256,
            repositories: 256,
            waivers: 256,
            bindings_per_owner: 100,
        }
    }
}

impl PolicyLimits {
    pub fn from_env() -> Result<Self> {
        let defaults = Self::default();
        Ok(Self {
            policies: policy_limit("LEDGER_POLICY_MAX_POLICIES", defaults.policies)?,
            classes: policy_limit("LEDGER_POLICY_MAX_CLASSES", defaults.classes)?,
            assignments: policy_limit("LEDGER_POLICY_MAX_ASSIGNMENTS", defaults.assignments)?,
            stages: policy_limit("LEDGER_POLICY_MAX_STAGES", defaults.stages)?,
            repositories: policy_limit("LEDGER_POLICY_MAX_REPOSITORIES", defaults.repositories)?,
            waivers: policy_limit("LEDGER_POLICY_MAX_WAIVERS", defaults.waivers)?,
            bindings_per_owner: policy_limit(
                "LEDGER_POLICY_MAX_BINDINGS_PER_OWNER",
                defaults.bindings_per_owner,
            )?,
        })
    }
}

fn policy_limit(name: &str, default: usize) -> Result<usize> {
    let Some(value) = optional_env(name)? else {
        return Ok(default);
    };
    value
        .trim()
        .parse::<std::num::NonZeroUsize>()
        .map(std::num::NonZeroUsize::get)
        .with_context(|| format!("{name} must be a positive whole number"))
}

fn optional_env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok((!value.is_empty()).then_some(value)),
        Err(VarError::NotPresent) => Ok(None),
        // The error itself would print the value, which can be a credential.
        Err(VarError::NotUnicode(_)) => bail!("{name} must be valid Unicode"),
    }
}

fn seconds(value: &str, name: &str) -> Result<i64> {
    let seconds = value
        .trim()
        .parse::<i64>()
        .with_context(|| format!("{name} must contain whole seconds"))?;
    ensure!(seconds >= 0, "{name} must contain nonnegative seconds");
    Ok(seconds)
}
