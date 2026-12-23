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
/// Each block of this many attestations starts with `CHECK_SLOTS` check attestations, followed by
/// one Git-hook run of the busy repository and Git-hook runs of the other active repositories, which
/// take them in turns of one push each. So 60 percent are hook runs, and the busy repository receives
/// 1,000 of 50,000 a day.
const BLOCK: u32 = 50;
const CHECK_SLOTS: u32 = 20;
const BUSY_SLOT: u32 = CHECK_SLOTS;
/// The rank of the busy repository, which is active and current.
const BUSY_RANK: u32 = 0;
/// A push links this many hook runs of a repository, in commits of `RUNS_PER_COMMIT` runs; the
/// last push of a repository takes the remaining runs.
const RUNS_PER_PUSH: u32 = 6;
const RUNS_PER_COMMIT: usize = 2;
const PUSHED_REF: &str = "refs/heads/main";

/// The volumes of a fixture. The default is a small smoke run.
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

    /// The scale profile of ledger:REQ-0156, with two days of attestations.
    pub const PROFILE: Self = Self {
        repositories: 10_000,
        attestations: 100_000,
        owners: 20,
        viewers: 200,
        access_per_repository: 30,
        bindings_per_owner: 50,
        assignments_per_owner: 200,
        classes_per_owner: 20,
        results_per_attestation: 20,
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
    pub hook_runs: Vec<HookRun>,
    pub pushes: Vec<Push>,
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

/// A Git-hook run without a commit, which a push links to the commits it covers.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct HookRun {
    pub owner: String,
    pub repository: String,
    pub id: String,
    pub run_id: String,
    pub received_at: DateTime<Utc>,
    pub rule_group: u32,
}

/// A push record with the commits it carried in push order and the runs of each commit.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Push {
    pub owner: String,
    pub repository: String,
    pub received_at: DateTime<Utc>,
    pub ref_updates: Vec<RefUpdate>,
    pub commits: Vec<PushedCommit>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RefUpdate {
    #[serde(rename = "ref")]
    pub ref_name: &'static str,
    pub old: Option<String>,
    pub new: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PushedCommit {
    pub commit: String,
    pub run_ids: Vec<String>,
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

        let checks = attestations / BLOCK * CHECK_SLOTS + (attestations % BLOCK).min(CHECK_SLOTS);
        let active = repositories.saturating_sub(repositories / 20).min(checks);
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
            attestations: Vec::with_capacity(checks as usize),
            hook_runs: Vec::with_capacity((attestations - checks) as usize),
            pushes: Vec::new(),
            policies: Vec::new(),
        };

        let mut runs_by_rank = BTreeMap::<u32, Vec<usize>>::new();
        let (mut check, mut hook) = (0, 0);
        for number in 0..attestations {
            let received_at =
                epoch() - TimeDelta::days(3) - TimeDelta::minutes(i64::from(attestations - number));
            let id = (u128::from(received_at.timestamp_millis().cast_unsigned()) << 80)
                | (0x7000 << 64)
                | (0x8000 << 48)
                | u128::from(number);
            let slot = number % BLOCK;
            if slot >= CHECK_SLOTS {
                let rank = if slot == BUSY_SLOT || active == 1 {
                    BUSY_RANK
                } else {
                    hook += 1;
                    1 + (hook - 1) / RUNS_PER_PUSH % (active - 1)
                };
                let repository = &data.repositories[rank as usize];
                runs_by_rank
                    .entry(rank)
                    .or_default()
                    .push(data.hook_runs.len());
                data.hook_runs.push(HookRun {
                    owner: repository.owner.clone(),
                    repository: repository.name.clone(),
                    id: Uuid::from_u128(id).to_string(),
                    run_id: run_id(seed, number),
                    received_at,
                    rule_group: 1 + rank % (RULE_SETS - 1),
                });
                continue;
            }
            let rank = check % active;
            let sequence = check / active;
            check += 1;
            let repository = &mut data.repositories[rank as usize];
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

        data.pushes = pushes(seed, &data.hook_runs, &runs_by_rank);
        data.policies = policies(seed, &data.repositories, scale);
        data
    }
}

impl Dataset {
    /// The newest pushed commit of the busy repository with its repository identity, if any hook
    /// run reached it.
    pub fn busy_commit(&self) -> Option<(String, &str)> {
        let busy = &self.repositories[BUSY_RANK as usize];
        let push = self
            .pushes
            .iter()
            .rev()
            .find(|push| (&push.owner, &push.repository) == (&busy.owner, &busy.name))?;
        let commit = push.commits.last()?;
        Some((identity(&busy.owner, &busy.name), commit.commit.as_str()))
    }
}

/// Links the hook runs of each repository through pushes of `RUNS_PER_PUSH` runs, each received a
/// second after its last run and moving the pushed ref from the previous push to its last commit.
fn pushes(seed: u64, runs: &[HookRun], runs_by_rank: &BTreeMap<u32, Vec<usize>>) -> Vec<Push> {
    let mut pushes = Vec::new();
    let mut commit_count = 0;
    for indexes in runs_by_rank.values() {
        let mut head: Option<String> = None;
        for group in indexes.chunks(RUNS_PER_PUSH as usize) {
            let commits: Vec<_> = group
                .chunks(RUNS_PER_COMMIT)
                .map(|commit_runs| {
                    commit_count += 1;
                    PushedCommit {
                        commit: hex(&hash(seed, "pushed", commit_count)),
                        run_ids: commit_runs
                            .iter()
                            .map(|index| runs[*index].run_id.clone())
                            .collect(),
                    }
                })
                .collect();
            let last = &runs[group[group.len() - 1]];
            let new = commits[commits.len() - 1].commit.clone();
            pushes.push(Push {
                owner: last.owner.clone(),
                repository: last.repository.clone(),
                received_at: last.received_at + TimeDelta::seconds(1),
                ref_updates: vec![RefUpdate {
                    ref_name: PUSHED_REF,
                    old: head.replace(new.clone()),
                    new,
                }],
                commits,
            });
        }
    }
    pushes.sort_by_key(|push| push.received_at);
    pushes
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
/// Sets that `ledger:REQ-0156` declares when each class holds ten of the 200 assignments: one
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

fn run_id(seed: u64, number: u32) -> String {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash(seed, "run", number)[..16]);
    Uuid::from_bytes(bytes).to_string()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

impl Attestation {
    pub fn repository_identity(&self) -> String {
        identity(&self.owner, &self.repository)
    }
}
