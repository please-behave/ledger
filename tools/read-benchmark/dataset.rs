use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The number of Rule Sets the seed registers; assignments and attestations refer to them.
pub const RULE_SETS: u32 = 120;
const TIERS: [&str; 3] = ["gold", "silver", "bronze"];
const LANGUAGES: [&str; 5] = ["rust", "java", "python", "go", "typescript"];
const TEAMS: u32 = 20;
const LISTED_REPOSITORIES: usize = 10;
/// One in this many assignments announces a third stage far enough ahead that it stays in the future.
const FUTURE_STAGE_SHARE: u8 = 4;
/// One in this many assignments of a class that lists repositories waives one of them until a date in the future.
const WAIVER_SHARE: u8 = 3;
const FUTURE_STAGE_DATE: &str = "2099-01-01";
const WAIVER_EXPIRIES: [&str; 3] = ["2098-06-01", "2098-09-01", "2098-12-01"];

/// The volumes of a fixture. The default is a small smoke run; the README lists the flags of the
/// scale profile in ledger:REQ-0063.
#[derive(Clone, Debug)]
pub struct Scale {
    pub repositories: u32,
    pub attestations: u32,
    pub owners: u32,
    pub viewers: u32,
    pub access_per_repository: u32,
    pub bindings_per_owner: u32,
    pub assignments_per_owner: u32,
    pub classes_per_owner: u32,
    pub results_per_attestation: u32,
}

impl Scale {
    pub const DEFAULT: Self = Self {
        repositories: 1_000,
        attestations: 20_000,
        owners: 1,
        viewers: 1,
        access_per_repository: 1,
        bindings_per_owner: 50,
        assignments_per_owner: 200,
        classes_per_owner: 20,
        results_per_attestation: 4,
    };

    pub fn validate(&self) -> Result<(), &'static str> {
        let counts = [
            self.repositories,
            self.attestations,
            self.owners,
            self.viewers,
            self.access_per_repository,
            self.bindings_per_owner,
            self.assignments_per_owner,
            self.classes_per_owner,
        ];
        if counts.contains(&0) {
            return Err("every volume must be at least 1");
        }
        if self.owners > self.repositories {
            return Err("every owner needs at least one repository");
        }
        if self.results_per_attestation == 0 || !self.results_per_attestation.is_multiple_of(2) {
            return Err("the results per attestation must be even, one half per Rule Set");
        }
        Ok(())
    }

    /// The checks in each of the two Rule Sets that every attestation binds.
    pub fn set_members(&self) -> u32 {
        self.results_per_attestation / 2
    }
}

impl Default for Scale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

pub fn epoch() -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::seconds(1_767_225_600)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Dataset {
    pub repositories: Vec<Repository>,
    pub attestations: Vec<Attestation>,
    pub policies: Vec<Policy>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Repository {
    pub owner: String,
    pub name: String,
    pub properties: BTreeMap<&'static str, String>,
    pub head: String,
    pub profile: Profile,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Current,
    Failing,
    Overdue,
    NeverIntegrated,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Attestation {
    pub owner: String,
    pub repository: String,
    pub id: String,
    pub commit: String,
    pub received_at: DateTime<Utc>,
    pub overall: &'static str,
    pub version: String,
    pub target: &'static str,
    pub rule_group: u32,
}

/// A policy that an owner binds, as the body of its registrations.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub owner: String,
    pub repository: String,
    pub classes: BTreeMap<String, Class>,
    pub assignments: Vec<Assignment>,
    pub waivers: Vec<Waiver>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Waiver {
    pub repository: String,
    pub rule_set: RuleSet,
    pub reason: &'static str,
    pub expires: &'static str,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Class {
    Attribute {
        name: &'static str,
        values: Vec<String>,
    },
    Repositories {
        repositories: Vec<String>,
    },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Assignment {
    pub rule_set: RuleSet,
    pub classes: Vec<String>,
    pub stages: Vec<Stage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuleSet {
    pub source: &'static str,
    pub path: &'static str,
    pub id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Stage {
    pub date: &'static str,
    pub minimum_version: String,
}

pub fn owner_name(number: u32) -> String {
    format!("benchmark-{number:02}")
}

pub fn identity(owner: &str, repository: &str) -> String {
    format!("github.com/{owner}/{repository}")
}

impl Dataset {
    pub fn generate(seed: u64, scale: &Scale) -> Self {
        assert!(scale.validate().is_ok(), "the scale is invalid");
        let Scale {
            repositories,
            attestations,
            ..
        } = *scale;
        let mut ranking: Vec<_> = (0..repositories)
            .map(|number| (hash(seed, "rank", number), number))
            .collect();
        ranking.sort_unstable();

        let active = repositories
            .saturating_sub(repositories / 20)
            .min(attestations);
        let mut data = Self {
            repositories: (0..repositories)
                .zip(&ranking)
                .map(|(rank, (_, number))| Repository {
                    owner: owner_name(rank % scale.owners),
                    name: format!("repo-{number:06}"),
                    properties: properties(&hash(seed, "properties", *number)),
                    head: hex(&hash(seed, "head", *number)),
                    profile: match rank {
                        rank if rank >= active => Profile::NeverIntegrated,
                        rank if (1..=active / 10).contains(&rank) => Profile::Failing,
                        rank if (active / 10 + 1..=active / 5).contains(&rank) => Profile::Overdue,
                        _ => Profile::Current,
                    },
                })
                .collect(),
            attestations: Vec::with_capacity(attestations as usize),
            policies: Vec::new(),
        };

        for number in 0..attestations {
            let rank = number % active;
            let sequence = number / active;
            let repository = &mut data.repositories[rank as usize];
            let received_at =
                epoch() - TimeDelta::days(3) - TimeDelta::minutes(i64::from(attestations - number));
            let id = (u128::from(received_at.timestamp_millis().cast_unsigned()) << 80)
                | (0x7000 << 64)
                | (0x8000 << 48)
                | u128::from(number);
            let commit = hex(&hash(seed, "commit", number));
            if repository.profile != Profile::Overdue {
                repository.head.clone_from(&commit);
            }
            data.attestations.push(Attestation {
                owner: repository.owner.clone(),
                repository: repository.name.clone(),
                id: Uuid::from_u128(id).to_string(),
                commit,
                received_at,
                overall: if repository.profile == Profile::Failing {
                    "FAIL"
                } else {
                    "PASS"
                },
                version: format!("v1.{sequence}.0"),
                target: ["staging", "production", "canary"][sequence as usize % 3],
                rule_group: 1 + rank % (RULE_SETS - 1),
            });
        }

        data.policies = policies(seed, &data.repositories, scale);
        data
    }
}

fn properties(hash: &[u8; 32]) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("tier", TIERS[usize::from(hash[0]) % TIERS.len()].to_owned()),
        ("team", format!("team-{:02}", u32::from(hash[1]) % TEAMS)),
        (
            "language",
            LANGUAGES[usize::from(hash[2]) % LANGUAGES.len()].to_owned(),
        ),
    ])
}

/// Binds the first repositories of each owner as policies. The owner's classes are spread over
/// those policies, and the assignments over the policies that declare a class, because an
/// assignment names classes of its own policy. A quarter of the assignments announce a third stage
/// in 2099, and a third of those that use a class listing repositories waive one of them, with an
/// expiry in 2098; both are drawn from the seed.
fn policies(seed: u64, repositories: &[Repository], scale: &Scale) -> Vec<Policy> {
    let mut policies = Vec::new();
    for owner_index in 0..scale.owners {
        let owner = owner_name(owner_index);
        let siblings: Vec<_> = repositories
            .iter()
            .filter(|repository| repository.owner == owner)
            .collect();
        let bound = siblings.len().min(scale.bindings_per_owner as usize);
        let holders = bound.min(scale.classes_per_owner as usize);
        let mut owner_policies: Vec<_> = siblings[..bound]
            .iter()
            .map(|repository| Policy {
                owner: owner.clone(),
                repository: repository.name.clone(),
                classes: BTreeMap::new(),
                assignments: Vec::new(),
                waivers: Vec::new(),
            })
            .collect();
        for class in 0..scale.classes_per_owner {
            owner_policies[class as usize % bound]
                .classes
                .insert(class_id(class), class_of(&owner, &siblings, class));
        }
        for draw_number in 0..scale.assignments_per_owner {
            let number = draw_number as usize;
            let policy = &mut owner_policies[number % holders];
            let declared: Vec<_> = policy.classes.keys().cloned().collect();
            let class = declared[number / holders % declared.len()].clone();
            let draw = hash(
                seed,
                "assignment",
                owner_index * scale.assignments_per_owner + draw_number,
            );
            let mut stages = vec![
                Stage {
                    date: "2026-01-01",
                    minimum_version: "1.0".to_owned(),
                },
                Stage {
                    date: "2026-03-01",
                    minimum_version: format!("1.{}", 1 + number % 5),
                },
            ];
            if draw[0].is_multiple_of(FUTURE_STAGE_SHARE) {
                stages.push(Stage {
                    date: FUTURE_STAGE_DATE,
                    minimum_version: "1.6".to_owned(),
                });
            }
            let rule_set = RuleSet {
                source: "github.com/benchmark/rules",
                path: "sets",
                id: format!("set-{}", number * 7 % RULE_SETS as usize),
            };
            if let Some(Class::Repositories { repositories }) = policy.classes.get(&class)
                && draw[1].is_multiple_of(WAIVER_SHARE)
                && let Some(waived) = repositories.get(usize::from(draw[2]) % repositories.len())
            {
                let waiver = Waiver {
                    repository: waived.clone(),
                    rule_set: rule_set.clone(),
                    reason: "Synthetic waiver for the read benchmark.",
                    expires: WAIVER_EXPIRIES[usize::from(draw[3]) % WAIVER_EXPIRIES.len()],
                };
                if !policy.waivers.iter().any(|known| {
                    (&known.repository, &known.rule_set) == (&waiver.repository, &waiver.rule_set)
                }) {
                    policy.waivers.push(waiver);
                }
            }
            policy.assignments.push(Assignment {
                rule_set,
                classes: vec![class],
                stages,
            });
        }
        policies.extend(owner_policies);
    }
    policies
}

fn class_id(number: u32) -> String {
    format!("class-{number:02}")
}

/// The classes of an owner are narrow, so that a repository falls under the 5 to 10 required Rule
/// Sets that `ledger:REQ-0063` declares when each class holds ten of the 200 assignments: one
/// tier, one language, a single team for each other even number and a short list of repositories
/// for each odd number from 3.
fn class_of(owner: &str, siblings: &[&Repository], number: u32) -> Class {
    match number {
        0 => Class::Attribute {
            name: "tier",
            values: vec![TIERS[0].to_owned()],
        },
        1 => Class::Attribute {
            name: "language",
            values: vec![LANGUAGES[0].to_owned()],
        },
        number if number % 2 == 0 => Class::Attribute {
            name: "team",
            values: vec![format!("team-{:02}", number % TEAMS)],
        },
        number => Class::Repositories {
            repositories: (0..siblings.len().min(LISTED_REPOSITORIES))
                .map(|offset| {
                    identity(
                        owner,
                        &siblings[(number as usize + offset) % siblings.len()].name,
                    )
                })
                .collect(),
        },
    }
}

fn hash(seed: u64, domain: &str, number: u32) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(seed.to_be_bytes());
    hash.update(domain.as_bytes());
    hash.update(number.to_be_bytes());
    hash.finalize().into()
}

fn hex(bytes: &[u8; 32]) -> String {
    format!("{:x}", sha2::digest::Output::<Sha256>::from(*bytes))
}

impl Attestation {
    pub fn repository_identity(&self) -> String {
        identity(&self.owner, &self.repository)
    }
}
