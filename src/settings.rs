//! Every environment variable the ledger reads, as published in `why/contracts/settings.json`.

use std::env::{self, VarError};

use anyhow::{Result, bail, ensure};

pub(crate) struct Setting<D> {
    pub(crate) name: &'static str,
    pub(crate) default: D,
}

/// Stands in the place of a default for a required setting, whose value is a secret.
pub(crate) struct RequiredSecret;

/// Declares the settings and, for the test, their list, so that none can be left out of it.
/// The compiler reports a setting that nothing reads.
macro_rules! settings {
    ($($constant:ident: $default:ty = $name:literal, $value:expr;)*) => {
        $(pub(crate) const $constant: Setting<$default> = Setting { name: $name, default: $value };)*

        #[cfg(test)]
        fn published() -> Vec<tests::Published> {
            vec![$((&$constant).into()),*]
        }
    };
}

settings! {
    BIND_ADDR: &str = "LEDGER_BIND_ADDR", "0.0.0.0:8080";
    DATABASE_URL: RequiredSecret = "LEDGER_DATABASE_URL", RequiredSecret;
    LOG: &str = "LEDGER_LOG", "info";
    OVERVIEW_GRACE_SECONDS: i64 = "LEDGER_OVERVIEW_GRACE_SECONDS", 3600;
    OVERVIEW_HEARTBEAT_STALE_SECONDS: i64 = "LEDGER_OVERVIEW_HEARTBEAT_STALE_SECONDS", 3600;
    OVERVIEW_OVERDUE_STEP_SECONDS: &[i64] = "LEDGER_OVERVIEW_OVERDUE_STEP_SECONDS", &[0, 86_400, 259_200, 604_800];
    POLICY_MAX_ASSIGNMENTS: usize = "LEDGER_POLICY_MAX_ASSIGNMENTS", 100;
    POLICY_MAX_BINDINGS_PER_OWNER: usize = "LEDGER_POLICY_MAX_BINDINGS_PER_OWNER", 100;
    POLICY_MAX_CLASSES: usize = "LEDGER_POLICY_MAX_CLASSES", 100;
    POLICY_MAX_POLICIES: usize = "LEDGER_POLICY_MAX_POLICIES", 100;
    POLICY_MAX_REPOSITORIES: usize = "LEDGER_POLICY_MAX_REPOSITORIES", 256;
    POLICY_MAX_STAGES: usize = "LEDGER_POLICY_MAX_STAGES", 256;
    POLICY_MAX_WAIVERS: usize = "LEDGER_POLICY_MAX_WAIVERS", 256;
    TIME_ZONE: &str = "LEDGER_TIME_ZONE", "UTC";
    VIEWER_ACCESS_MAX_AGE_SECONDS: i64 = "LEDGER_VIEWER_ACCESS_MAX_AGE_SECONDS", 86_400;
}

/// The former name of `BIND_ADDR`, which is no setting any more.
const FORMER_BIND_ADDR: Setting<()> = Setting {
    name: "LEDGER_LISTEN_ADDRESS",
    default: (),
};

pub(crate) fn refuse_former_names() -> Result<()> {
    ensure!(
        FORMER_BIND_ADDR.value()?.is_none(),
        "{} is no longer read, set {} instead",
        FORMER_BIND_ADDR.name,
        BIND_ADDR.name
    );
    Ok(())
}

impl<D> Setting<D> {
    /// The configured value; an empty one counts as unset.
    pub(crate) fn value(&self) -> Result<Option<String>> {
        match env::var(self.name) {
            Ok(value) => Ok((!value.is_empty()).then_some(value)),
            Err(VarError::NotPresent) => Ok(None),
            // The error itself would print the value, which can be a credential.
            Err(VarError::NotUnicode(_)) => bail!("{} must be valid Unicode", self.name),
        }
    }
}

impl Setting<&str> {
    pub(crate) fn text(&self) -> Result<String> {
        Ok(self.value()?.unwrap_or_else(|| self.default.to_owned()))
    }
}

#[cfg(test)]
#[path = "../tests/settings/mod.rs"]
mod tests;
