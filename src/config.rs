use crate::settings::{self, Setting};
use anyhow::{Context, Result, ensure};
use chrono::TimeDelta;
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

pub fn database_url() -> Result<String> {
    let setting = settings::DATABASE_URL;
    setting
        .value()?
        .with_context(|| format!("{} must be set", setting.name))
}

pub fn listen_address() -> Result<SocketAddr> {
    settings::refuse_former_names()?;
    let Setting { name, default } = settings::BIND_ADDR;
    settings::BIND_ADDR
        .text()?
        .parse()
        .with_context(|| format!("{name} must be an address such as {default}"))
}

pub fn log_filter() -> Result<EnvFilter> {
    let Setting { name, default } = settings::LOG;
    EnvFilter::builder()
        .parse(settings::LOG.text()?)
        .with_context(|| format!("{name} must be a tracing filter directive such as {default}"))
}

#[must_use]
pub fn default_log_filter() -> EnvFilter {
    EnvFilter::new(settings::LOG.default)
}

/// The time zone whose calendar days the ledger computes, compares and accepts.
#[derive(Clone, PartialEq, Eq)]
pub struct TimeZone(String);

impl Default for TimeZone {
    fn default() -> Self {
        Self::named(settings::TIME_ZONE.default)
    }
}

impl TimeZone {
    #[must_use]
    pub fn named(name: &str) -> Self {
        Self(name.to_owned())
    }

    pub fn from_env() -> Result<Self> {
        settings::TIME_ZONE.text().map(Self)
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
            heartbeat_staleness: TimeDelta::seconds(
                settings::OVERVIEW_HEARTBEAT_STALE_SECONDS.default,
            ),
            grace_seconds: settings::OVERVIEW_GRACE_SECONDS.default,
            overdue_step_seconds: settings::OVERVIEW_OVERDUE_STEP_SECONDS.default.to_vec(),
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
        if let Some(duration) = positive_duration(&settings::OVERVIEW_HEARTBEAT_STALE_SECONDS)? {
            config.heartbeat_staleness = duration;
        }
        let grace = settings::OVERVIEW_GRACE_SECONDS;
        if let Some(value) = grace.value()? {
            config.grace_seconds = seconds(&value, grace.name)?;
        }
        let steps = settings::OVERVIEW_OVERDUE_STEP_SECONDS;
        if let Some(value) = steps.value()? {
            config.overdue_step_seconds = value
                .split(',')
                .map(|step| seconds(step, steps.name))
                .collect::<Result<_>>()?;
            ensure!(
                config.overdue_step_seconds.first() == Some(&0)
                    && config
                        .overdue_step_seconds
                        .is_sorted_by(|left, right| left < right),
                "{} must start at zero and strictly increase",
                steps.name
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
            access_max_age: TimeDelta::seconds(settings::VIEWER_ACCESS_MAX_AGE_SECONDS.default),
        }
    }
}

impl ViewerConfig {
    pub fn from_env() -> Result<Self> {
        let mut config = Self::default();
        if let Some(duration) = positive_duration(&settings::VIEWER_ACCESS_MAX_AGE_SECONDS)? {
            config.access_max_age = duration;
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
            policies: settings::POLICY_MAX_POLICIES.default,
            classes: settings::POLICY_MAX_CLASSES.default,
            assignments: settings::POLICY_MAX_ASSIGNMENTS.default,
            stages: settings::POLICY_MAX_STAGES.default,
            repositories: settings::POLICY_MAX_REPOSITORIES.default,
            waivers: settings::POLICY_MAX_WAIVERS.default,
            bindings_per_owner: settings::POLICY_MAX_BINDINGS_PER_OWNER.default,
        }
    }
}

impl PolicyLimits {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            policies: policy_limit(&settings::POLICY_MAX_POLICIES)?,
            classes: policy_limit(&settings::POLICY_MAX_CLASSES)?,
            assignments: policy_limit(&settings::POLICY_MAX_ASSIGNMENTS)?,
            stages: policy_limit(&settings::POLICY_MAX_STAGES)?,
            repositories: policy_limit(&settings::POLICY_MAX_REPOSITORIES)?,
            waivers: policy_limit(&settings::POLICY_MAX_WAIVERS)?,
            bindings_per_owner: policy_limit(&settings::POLICY_MAX_BINDINGS_PER_OWNER)?,
        })
    }
}

fn policy_limit(setting: &Setting<usize>) -> Result<usize> {
    let Some(value) = setting.value()? else {
        return Ok(setting.default);
    };
    value
        .trim()
        .parse::<std::num::NonZeroUsize>()
        .map(std::num::NonZeroUsize::get)
        .with_context(|| format!("{} must be a positive whole number", setting.name))
}

fn positive_duration(setting: &Setting<i64>) -> Result<Option<TimeDelta>> {
    let Some(value) = setting.value()? else {
        return Ok(None);
    };
    TimeDelta::try_seconds(seconds(&value, setting.name)?)
        .filter(|duration| *duration > TimeDelta::zero())
        .with_context(|| format!("{} must be a positive duration", setting.name))
        .map(Some)
}

fn seconds(value: &str, name: &str) -> Result<i64> {
    let seconds = value
        .trim()
        .parse::<i64>()
        .with_context(|| format!("{name} must contain whole seconds"))?;
    ensure!(seconds >= 0, "{name} must contain nonnegative seconds");
    Ok(seconds)
}
