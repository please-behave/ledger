#[path = "../tools/read-benchmark/dataset.rs"]
mod dataset;

use dataset::{Class, Dataset, Profile, Scale, epoch, identity};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[test]
fn the_default_benchmark_fixture_is_seeded_and_has_mixed_repository_profiles() {
    let scale = Scale::default();
    let data = Dataset::generate(42, &scale);
    assert_eq!(data, Dataset::generate(42, &scale));
    assert_ne!(data, Dataset::generate(43, &scale));
    assert_eq!(data.repositories.len(), 1_000);
    assert_eq!(data.attestations.len(), 8_000);
    assert_eq!(data.hook_runs.len(), 12_000);

    let latest: std::collections::HashMap<_, _> = data
        .attestations
        .iter()
        .map(|row| (row.repository.as_str(), row))
        .collect();
    let mut current = 0;
    let mut failing = 0;
    let mut overdue = 0;
    let mut never_integrated = 0;
    for repository in &data.repositories {
        let attestation = latest.get(repository.name.as_str());
        match repository.profile {
            Profile::Current => {
                let attestation = attestation.unwrap();
                assert_eq!(repository.head, attestation.commit);
                assert_eq!(attestation.overall, "PASS");
                current += 1;
            }
            Profile::Failing => {
                let attestation = attestation.unwrap();
                assert_eq!(repository.head, attestation.commit);
                assert_eq!(attestation.overall, "FAIL");
                failing += 1;
            }
            Profile::Overdue => {
                assert_ne!(repository.head, attestation.unwrap().commit);
                overdue += 1;
            }
            Profile::NeverIntegrated => {
                assert!(attestation.is_none());
                never_integrated += 1;
            }
        }
    }
    assert!(current > data.repositories.len() / 2);
    assert!(failing > 0 && overdue > 0 && never_integrated > 0);

    let targets: HashSet<_> = data.attestations.iter().map(|row| row.target).collect();
    assert_eq!(targets, HashSet::from(["staging", "production", "canary"]));
}

#[test]
fn benchmark_fixture_honors_small_counts_and_preserves_attestation_order() {
    for (repositories, attestations) in [(1, 1), (3, 17), (17, 3)] {
        let scale = Scale {
            repositories,
            attestations,
            ..Scale::default()
        };
        let data = Dataset::generate(1, &scale);
        assert_eq!(data.repositories.len(), repositories as usize);
        assert_eq!(data.attestations.len(), attestations as usize);
        assert!(
            data.attestations
                .is_sorted_by(|left, right| left.id < right.id)
        );

        let releases: HashSet<_> = data
            .attestations
            .iter()
            .map(|row| (row.repository_identity(), &row.version))
            .collect();
        assert_eq!(releases.len(), attestations as usize);
        for row in data.attestations {
            assert_eq!(Uuid::parse_str(&row.id).unwrap().get_version_num(), 7);
            assert!(row.received_at < epoch());
            assert!((1..120).contains(&row.rule_group));
        }
    }
}

fn profile() -> Scale {
    Scale {
        repositories: 10_000,
        attestations: 1,
        owners: 20,
        viewers: 200,
        access_per_repository: 30,
        results_per_attestation: 20,
        ..Scale::default()
    }
}

#[test]
fn the_scale_profile_spreads_repositories_over_owners_with_properties() {
    let data = Dataset::generate(7, &profile());
    let mut per_owner = BTreeMap::<_, u32>::new();
    for repository in &data.repositories {
        *per_owner.entry(repository.owner.as_str()).or_default() += 1;
        assert_eq!(
            repository.properties.keys().copied().collect::<Vec<_>>(),
            ["language", "team", "tier"]
        );
    }
    assert_eq!(per_owner.len(), 20);
    assert!(per_owner.values().all(|count| *count == 500));
    let values: HashSet<_> = data
        .repositories
        .iter()
        .map(|repository| &repository.properties["team"])
        .collect();
    assert_eq!(values.len(), 20);
    assert_eq!(profile().set_members(), 10);
}

#[test]
fn the_scale_profile_binds_policies_with_classes_assignments_and_stages_per_owner() {
    let data = Dataset::generate(7, &profile());
    let mut owners = BTreeMap::<&str, Vec<_>>::new();
    for policy in &data.policies {
        owners
            .entry(policy.owner.as_str())
            .or_default()
            .push(policy);
    }
    assert_eq!(owners.len(), 20);
    for (owner, policies) in owners {
        let sources: HashSet<_> = policies.iter().map(|policy| &policy.repository).collect();
        assert_eq!(sources.len(), 50);
        assert!(
            data.repositories
                .iter()
                .filter(|repository| sources.contains(&repository.name))
                .all(|repository| repository.owner == owner)
        );
        assert_eq!(
            policies
                .iter()
                .map(|policy| policy.classes.len())
                .sum::<usize>(),
            20
        );
        assert_eq!(
            policies
                .iter()
                .map(|policy| policy.assignments.len())
                .sum::<usize>(),
            200
        );
        for policy in policies {
            for assignment in &policy.assignments {
                assert_eq!(assignment.classes.len(), 1);
                assert!(
                    assignment
                        .classes
                        .iter()
                        .all(|class| policy.classes.contains_key(class))
                );
                assert!(
                    assignment
                        .stages
                        .is_sorted_by(|left, right| left.date < right.date)
                );
                assert!(assignment.rule_set.id.starts_with("set-"));
            }
            for class in policy.classes.values() {
                if let Class::Repositories { repositories } = class {
                    let listed: HashSet<_> = repositories.iter().collect();
                    assert_eq!(listed.len(), repositories.len());
                    assert!(repositories.iter().all(
                        |listed| *listed == identity(owner, listed.rsplit('/').next().unwrap())
                    ));
                }
            }
        }
    }
}

#[test]
fn small_scales_bind_no_more_policies_than_an_owner_has_repositories() {
    let scale = Scale {
        repositories: 6,
        attestations: 6,
        owners: 3,
        bindings_per_owner: 50,
        classes_per_owner: 20,
        assignments_per_owner: 5,
        ..Scale::default()
    };
    let data = Dataset::generate(3, &scale);
    assert_eq!(data.policies.len(), 6);
    for policy in &data.policies {
        assert!(policy.assignments.iter().all(|assignment| {
            assignment
                .classes
                .iter()
                .all(|class| policy.classes.contains_key(class))
        }));
    }
    assert_eq!(
        data.policies
            .iter()
            .map(|policy| policy.assignments.len())
            .sum::<usize>(),
        3 * 5
    );
}

#[test]
fn a_day_of_the_scale_profile_links_hook_runs_through_pushes_of_three_commits() {
    let scale = Scale {
        attestations: 50_000,
        ..profile()
    };
    let data = Dataset::generate(7, &scale);
    assert_eq!(data.pushes, Dataset::generate(7, &scale).pushes);
    assert_eq!(data.attestations.len(), 20_000);
    assert_eq!(data.hook_runs.len(), 30_000);

    let (busy, commit) = data.busy_commit().unwrap();
    let busy_runs = data
        .hook_runs
        .iter()
        .filter(|run| identity(&run.owner, &run.repository) == busy)
        .count();
    assert!(busy_runs == 1_000, "{busy_runs} busy runs");

    let pushed: Vec<_> = data.pushes.iter().flat_map(|push| &push.commits).collect();
    let linked: Vec<_> = pushed.iter().flat_map(|commit| &commit.run_ids).collect();
    // Only the last push of a repository may carry fewer runs, and every repository but the busy
    // one receives whole pushes.
    let partial_pushes = data
        .pushes
        .iter()
        .filter(|push| push.commits.len() != 3)
        .count();
    let partial_commits = pushed
        .iter()
        .filter(|commit| commit.run_ids.len() != 2)
        .count();
    assert!(partial_pushes <= 2, "{partial_pushes} partial pushes");
    assert!(partial_commits <= 2, "{partial_commits} partial commits");
    let runs: HashSet<_> = data.hook_runs.iter().map(|run| &run.run_id).collect();
    assert_eq!(runs.len(), data.hook_runs.len());
    assert_eq!(linked.iter().copied().collect::<HashSet<_>>(), runs);
    assert_eq!(linked.len(), runs.len());

    assert!(data.pushes.is_sorted_by_key(|push| push.received_at));
    let mut heads = BTreeMap::new();
    for push in &data.pushes {
        let [update] = &push.ref_updates[..] else {
            panic!("a push updates one ref");
        };
        let previous = heads.insert(&push.repository, &update.new);
        assert_eq!(update.old.as_ref(), previous);
        assert_eq!(update.new, push.commits.last().unwrap().commit);
    }
    let busy_push = data
        .pushes
        .iter()
        .rfind(|push| identity(&push.owner, &push.repository) == busy)
        .unwrap();
    assert_eq!(busy_push.commits.last().unwrap().commit, commit);
}

#[test]
fn a_scale_needs_even_results_and_no_more_owners_than_repositories() {
    assert!(Scale::default().validate().is_ok());
    for scale in [
        Scale {
            results_per_attestation: 3,
            ..Scale::default()
        },
        Scale {
            owners: 2_000,
            ..Scale::default()
        },
        Scale {
            viewers: 0,
            ..Scale::default()
        },
    ] {
        assert!(scale.validate().is_err());
    }
}

#[test]
fn the_scale_profile_requires_five_to_ten_rule_sets_of_a_repository_on_average() {
    let data = Dataset::generate(7, &profile());
    let mut required = 0;
    for repository in &data.repositories {
        let mut sets = HashSet::new();
        for policy in data
            .policies
            .iter()
            .filter(|policy| policy.owner == repository.owner)
        {
            for assignment in &policy.assignments {
                let member = assignment
                    .classes
                    .iter()
                    .any(|class| match &policy.classes[class] {
                        Class::Attribute { name, values } => {
                            values.contains(&repository.properties[name])
                        }
                        Class::Repositories { repositories } => {
                            repositories.contains(&identity(&repository.owner, &repository.name))
                        }
                    });
                if member {
                    sets.insert(&assignment.rule_set.id);
                }
            }
        }
        required += sets.len();
    }
    let repositories = data.repositories.len();
    assert!(
        (5 * repositories..=10 * repositories).contains(&required),
        "{required} Rule Sets in {repositories} repositories"
    );
}
