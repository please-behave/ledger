// The class and custom property filters of a selection of repositories, shared by the reports
// over a period and the repository overview. `repository_selection_sql!` expands to a condition on
// a column of repository identities that requires the CTE `visible` (column `repository_id`) and takes the class's
// policy source, path, ref and class ID and the property name and value as six parameters, each
// null when its filter is not used. The custom plan of each request folds away a filter that is
// not used.

/// The visible repositories that belong to a class of a policy, as the repository policy read
/// decides it today. `source` is a name of the policy as `policy_source_named` accepts it.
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

// A class is evaluated over the visible repositories of the owners that ever bound the class's
// policy, with the membership rules of `policy_members.sql`, which leaves out ended bindings, so that
// no second implementation of them exists. `$viewable` is the CTE of all repositories the viewer may
// see, which decides by which names they find the policy; `visible` can be narrower.
macro_rules! repository_selection_sql {
    ($viewable:literal, $repository:literal, $source:literal, $path:literal, $reference:literal,
     $class:literal, $property:literal, $value:literal) => {
        concat!(
            "(",
            $source,
            "::text is null or ",
            $repository,
            " in (
                 with repositories as (
                     select platform, host, owner, repository_id,
                            archived or gone_at is not null as archived, fork
                     from repository_inventory
                     where repository_id in (select repository_id from visible)
                       and (platform, host, owner) in (
                           select platform, host, owner
                           from policy_binding_events
                           where event = 'bound' and (path, ref) = (",
            $path,
            ", ",
            $reference,
            ")
                             and policy_source_named(",
            $source,
            ", repository_id, source,
                                 repository_id in (select repository_id from ",
            $viewable,
            ")))
                 ), ",
            include_str!("policy_members.sql"),
            "
                 select m.repository_id
                 from members as m
                 join policy_states as p on p.id = m.state_id
                 where (m.path, m.ref, m.class_id) = (",
            $path,
            ", ",
            $reference,
            ", ",
            $class,
            ")
                   and policy_source_named(",
            $source,
            ", p.repository_id, m.source,
                       p.repository_id in (select repository_id from ",
            $viewable,
            "))
             )) and (",
            $property,
            "::text is null or ",
            $repository,
            " in (
                 select stored.repository_id
                 from repository_properties as stored
                 where stored.coverage = 'known'
                   and (stored.properties -> ",
            $property,
            "::text) ? ",
            $value,
            "::text
             ))"
        )
    };
}
pub(crate) use repository_selection_sql;
