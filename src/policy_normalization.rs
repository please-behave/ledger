use crate::policy_registration::Class;
use crate::repository_identity::RepositoryIdentity;
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub use crate::policy_registration::PolicyDocument;

#[derive(Default)]
struct Rows {
    class_ids: Vec<String>,
    class_types: Vec<&'static str>,
    class_attributes: Vec<Option<String>>,
    value_classes: Vec<String>,
    values: Vec<String>,
    positions: Vec<i32>,
    rule_set_sources: Vec<String>,
    rule_set_paths: Vec<String>,
    rule_set_ids: Vec<String>,
    assignment_positions: Vec<i32>,
    assignment_classes: Vec<String>,
    stage_positions: Vec<i32>,
    stage_dates: Vec<String>,
    stage_versions: Vec<String>,
    waiver_repositories: Vec<RepositoryIdentity>,
    waiver_sources: Vec<String>,
    waiver_paths: Vec<String>,
    waiver_ids: Vec<String>,
    waiver_reasons: Vec<String>,
    waiver_expiries: Vec<String>,
}

impl Rows {
    fn of(document: &PolicyDocument) -> Self {
        let body = document.body();
        let mut rows = Self::default();
        for (id, class) in &body.classes {
            rows.class_ids.push(id.clone());
            let (kind, attribute, values) = match class {
                Class::All => ("all", None, Vec::new()),
                Class::Attribute { name, values } => {
                    ("attribute", Some(name.clone()), values.clone())
                }
                Class::Repositories { repositories } => {
                    let identities: BTreeSet<_> = repositories
                        .iter()
                        .map(|repository| RepositoryIdentity::new(repository).to_string())
                        .collect();
                    ("repositories", None, identities.into_iter().collect())
                }
            };
            rows.class_types.push(kind);
            rows.class_attributes.push(attribute);
            for value in values {
                rows.value_classes.push(id.clone());
                rows.values.push(value);
            }
        }
        for (position, assignment) in (0_i32..).zip(&body.assignments) {
            rows.positions.push(position);
            rows.rule_set_sources
                .push(assignment.rule_set.source.clone());
            rows.rule_set_paths.push(assignment.rule_set.path.clone());
            rows.rule_set_ids.push(assignment.rule_set.id.clone());
            for class in &assignment.classes {
                rows.assignment_positions.push(position);
                rows.assignment_classes.push(class.clone());
            }
            for stage in &assignment.stages {
                rows.stage_positions.push(position);
                rows.stage_dates.push(stage.date.clone());
                rows.stage_versions.push(stage.minimum_version.clone());
            }
        }
        for waiver in &body.waivers {
            rows.waiver_repositories
                .push(RepositoryIdentity::new(&waiver.repository));
            rows.waiver_sources.push(waiver.rule_set.source.clone());
            rows.waiver_paths.push(waiver.rule_set.path.clone());
            rows.waiver_ids.push(waiver.rule_set.id.clone());
            rows.waiver_reasons.push(waiver.reason.clone());
            rows.waiver_expiries.push(waiver.expires.clone());
        }
        rows
    }
}

/// Writes the classes, assignments, stages and waivers of a new policy state.
pub async fn store(
    connection: &mut PgConnection,
    state: i64,
    document: &PolicyDocument,
) -> Result<(), sqlx::Error> {
    let rows = Rows::of(document);
    sqlx::query(
        "insert into policy_state_classes (state_id, class_id, type, attribute_name)
         select $1, * from unnest($2::text[], $3::text[], $4::text[])",
    )
    .bind(state)
    .bind(&rows.class_ids)
    .bind(&rows.class_types)
    .bind(&rows.class_attributes)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "insert into policy_state_class_values (state_id, class_id, value)
         select $1, * from unnest($2::text[], $3::text[])",
    )
    .bind(state)
    .bind(&rows.value_classes)
    .bind(&rows.values)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "insert into policy_state_assignments (state_id, position, rule_set_source, rule_set_path, rule_set_id)
         select $1, * from unnest($2::int[], $3::text[], $4::text[], $5::text[])",
    )
    .bind(state)
    .bind(&rows.positions)
    .bind(&rows.rule_set_sources)
    .bind(&rows.rule_set_paths)
    .bind(&rows.rule_set_ids)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "insert into policy_state_assignment_classes (state_id, position, class_id)
         select $1, * from unnest($2::int[], $3::text[])",
    )
    .bind(state)
    .bind(&rows.assignment_positions)
    .bind(&rows.assignment_classes)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "insert into policy_state_assignment_stages (state_id, position, stage_date, minimum_version)
         select $1, position, stage_date::date, minimum_version
         from unnest($2::int[], $3::text[], $4::text[]) as stage(position, stage_date, minimum_version)",
    )
    .bind(state)
    .bind(&rows.stage_positions)
    .bind(&rows.stage_dates)
    .bind(&rows.stage_versions)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "insert into policy_state_waivers (state_id, repository, rule_set_source, rule_set_path, rule_set_id, reason, expires)
         select $1, repository, rule_set_source, rule_set_path, rule_set_id, reason, expires::date
         from unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[])
             as waiver(repository, rule_set_source, rule_set_path, rule_set_id, reason, expires)",
    )
    .bind(state)
    .bind(&rows.waiver_repositories)
    .bind(&rows.waiver_sources)
    .bind(&rows.waiver_paths)
    .bind(&rows.waiver_ids)
    .bind(&rows.waiver_reasons)
    .bind(&rows.waiver_expiries)
    .execute(&mut *connection)
    .await?;
    Ok(())
}
