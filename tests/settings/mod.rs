//! @verifies REQ-0184

use std::{fs, path::Path};

use serde::{Deserialize, Serialize};

use super::{RequiredSecret, Setting, published};

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Published {
    name: String,
    required: bool,
    default: Option<String>,
    secret: bool,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: u32,
    settings: Vec<Published>,
}

impl Published {
    fn optional(name: &str, default: String) -> Self {
        Self {
            name: name.to_owned(),
            required: false,
            default: Some(default),
            secret: false,
        }
    }
}

impl From<&Setting<RequiredSecret>> for Published {
    fn from(setting: &Setting<RequiredSecret>) -> Self {
        Self {
            name: setting.name.to_owned(),
            required: true,
            default: None,
            secret: true,
        }
    }
}

impl From<&Setting<&str>> for Published {
    fn from(setting: &Setting<&str>) -> Self {
        Self::optional(setting.name, setting.default.to_owned())
    }
}

impl From<&Setting<i64>> for Published {
    fn from(setting: &Setting<i64>) -> Self {
        Self::optional(setting.name, setting.default.to_string())
    }
}

impl From<&Setting<usize>> for Published {
    fn from(setting: &Setting<usize>) -> Self {
        Self::optional(setting.name, setting.default.to_string())
    }
}

impl From<&Setting<&[i64]>> for Published {
    fn from(setting: &Setting<&[i64]>) -> Self {
        let steps: Vec<_> = setting.default.iter().map(i64::to_string).collect();
        Self::optional(setting.name, steps.join(","))
    }
}

#[test]
fn the_published_list_matches_the_settings_in_the_code() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("why/contracts/settings.json");
    let document: Document = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let mut settings = published();
    settings.sort_by(|left, right| left.name.cmp(&right.name));
    let expected = Document {
        format: 1,
        settings,
    };
    assert_eq!(
        document,
        expected,
        "why/contracts/settings.json must read:\n{}",
        serde_json::to_string_pretty(&expected).unwrap()
    );
}

#[test]
fn only_the_settings_module_reads_the_environment() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in fs::read_dir(sources).unwrap() {
        let path = entry.unwrap().path();
        assert!(
            path.is_file(),
            "{} is not covered by this test",
            path.display()
        );
        if path.file_name().unwrap() != "settings.rs" {
            let source = fs::read_to_string(&path).unwrap();
            assert!(
                !source.contains("env::var") && !source.contains("env::{"),
                "{} reads the environment, declare the variable in src/settings.rs",
                path.display()
            );
        }
    }
}
