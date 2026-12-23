# Policy document

A `policy.toml` file starts with `kind = "please-behave/policy"`,
`format = 2`, and may carry a string `version` that has no effect on what applies
(why:DEC-0065). The
[document schema](policy-document.schema.json) describes the parsed TOML in
JSON form. Versions follow why:DEC-0039 and the Rule Set registration limit
of 64 characters. Repository sources use the same normalized Git identities
as Rule Set registrations, including a Git host without a port.

`classes` is a table keyed by class ID. A class has one selector.

| `type` | Selector fields |
|---|---|
| `all` | Selects all repositories in the owner. |
| `attribute` | `name` names a repository attribute in 1 to 256 Unicode characters without NUL. `values` lists the non-empty strings that match it. |
| `repositories` | `repositories` lists normalized repository identities of at most 256 Unicode characters. Entries that differ only in case name the same repository. |

Each entry in `assignments` carries a `rule_set` table with `source`, `path`
and `id`, a nonempty list of distinct declared class IDs in `classes`, and
one or more `stages`. A stage has a string `date`, a calendar date in the
[time zone of the ledger](../read/viewer-access.md#time-zone) (`YYYY-MM-DD`,
also accepting a TOML local date mapped to this string) and a
string `minimum_version`. Dates are unique within each assignment. When
ordered by date, the minimum version stays the same or increases numerically.
Empty `assignments` declares a policy without assignments. A document with
no assignments may have empty `classes`.

The optional `waivers` list declares exceptions (why:DEC-0046). A waiver names
one `repository` by its normalized identity of at most 256 Unicode characters
and one `rule_set` with `source`,
`path` and `id`, and carries a `reason` of 1 to 1,024 characters and an
`expires` date in the form of a stage date. A document waives a repository and
Rule Set at most once; repository identities that differ only in case name
the same repository. An absent and an empty list declare no waivers. A waiver
needs no assignment of its own document: it takes effect for a repository and
Rule Set that any policy bound by the same owner requires, as the
[repository policy read](../read/repository-policy.md#evaluation) evaluates it.

The [canonical policy digest](../rule-digest/policy-digest.md) identifies the
submitted policy content independent of the order of its lists. It is
computed over the identities as submitted, while classes and waivers match
repositories case-insensitively
([repository identities](../README.md#repository-identities)).
