// The class and custom property filters of a selection of repositories, shared by the reports
// over a period and the repository overview. `repository_selection_sql!` expands to a condition on
// a repository column that requires the CTE `visible` (column `repository`) and takes the class's
// policy source, path, ref and class ID and the property name and value as six parameters, each
// null when its filter is not used. The custom plan of each request folds away a filter that is
// not used.

/// The visible repositories that belong to a class of a policy, as the repository policy read
/// decides it today.
pub(crate) struct ClassFilter {
    pub source: String,
    pub path: String,
    pub reference: String,
    pub id: String,
}

/// The visible repositories whose known custom property `name` is `value` or a list that contains
/// it.
pub(crate) struct PropertyFilter {
    pub name: String,
    pub value: String,
}

/// The class and custom property filters of a selection; both apply when both are given.
#[derive(Default)]
pub(crate) struct SelectionFilters {
    pub class: Option<ClassFilter>,
    pub property: Option<PropertyFilter>,
}

impl SelectionFilters {
    pub(crate) fn is_empty(&self) -> bool {
        self.class.is_none() && self.property.is_none()
    }

    /// The six parameters of `repository_selection_sql!`, in its order.
    pub(crate) fn parameters(&self) -> [Option<&str>; 6] {
        let class = self.class.as_ref();
        let property = self.property.as_ref();
        [
            class.map(|class| class.source.as_str()),
            class.map(|class| class.path.as_str()),
            class.map(|class| class.reference.as_str()),
            class.map(|class| class.id.as_str()),
            property.map(|property| property.name.as_str()),
            property.map(|property| property.value.as_str()),
        ]
    }
}

// A class is evaluated over the visible repositories of the owners whose latest binding event of
// the class's policy binds it, with the membership rules of `policy_members.sql`, so that no
// second implementation of them exists.
macro_rules! repository_selection_sql {
    ($repository:literal, $source:literal, $path:literal, $reference:literal, $class:literal,
     $property:literal, $value:literal) => {
        concat!(
            "(", $source, "::text is null or ", $repository, " in (
                 with repositories as (
                     select platform, host, owner, name, repository,
                            archived or gone_at is not null as archived, fork
                     from repository_inventory
                     where repository in (select repository from visible)
                       and (platform, host, owner) in (
                           select platform, host, owner
                           from (
                               select distinct on (platform, host, owner) platform, host, owner, event
                               from policy_binding_events
                               where (source, path, ref) = (", $source, ", ", $path, ", ", $reference, ")
                               order by platform, host, owner, id desc
                           ) as latest
                           where event = 'bound')
                 ), ",
            include_str!("policy_members.sql"),
            "
                 select repository from members
                 where (source, path, ref, class_id) = (", $source, ", ", $path, ", ", $reference, ", ", $class, ")
             )) and (", $property, "::text is null or ", $repository, " in (
                 select inventory.repository
                 from repository_inventory as inventory
                 join repository_properties as stored using (platform, host, owner, name)
                 where stored.coverage = 'known'
                   and (stored.properties -> ", $property, "::text) ? ", $value, "::text
             ))"
        )
    };
}
pub(crate) use repository_selection_sql;
