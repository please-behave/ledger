create table repository_policy_summaries (
    repository text not null check (char_length(repository) between 1 and 256),
    applies_from date not null,
    outcome text not null check (outcome in ('no_evidence', 'missing', 'outdated', 'failing', 'met')),
    reasons jsonb not null check (jsonb_typeof(reasons) = 'array'),
    primary key (repository, applies_from)
);
