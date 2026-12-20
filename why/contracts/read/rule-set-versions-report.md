# Rule Set versions in use

`GET /v1/reports/rule-set-versions` states how the versions of one Rule Set
were used by the visible repositories over a period. It takes the Rule Set
scope `rule_set_source`, `rule_set_path` and `rule_set_id` and the period of
the [compliance over time report](compliance-report.md#scope-and-period),
which also defines the visibility, the UTC day boundaries and the errors. Any
other scope, a missing part of the Rule Set or a parameter of another report
returns `400`. The [response schema](rule-set-versions-report.schema.json)
defines the shape and [api.yaml](api.yaml) the compatibility version.

Repositories archived today count only with `include_archived=true`, and a
repository marked gone counts as on the repository overview
([archived and gone repositories](compliance-report.md#archived-and-gone-repositories)).

The read uses what the ledger keeps for each check attestation it stores
([REQ-0129](../../requirements/REQ-0129.yaml)): per repository and version the
first and the last time a check bound that version for `check`. A repository
**used** a version on every UTC day from the day it was first seen with it to
the day it was last seen with it, both included. The ledger keeps no times in
between, so a repository that stopped using a version and resumed it later
counts as using it throughout, and a repository counts for two versions on a
day on which it moved from one to the other or used both.

`set` echoes the Rule Set. `versions` holds each version that a visible
repository used on a day of the period, ordered by numeric major, minor and
patch. A.B and A.B.0 are one version, spelled as it was first seen. Each has:

| Field | Meaning |
| --- | --- |
| `version` | The version. |
| `first_seen` | The first UTC day on which a visible repository used it, which may lie before the period. |
| `last_seen` | The last UTC day on which a visible repository used it, which may be today. |
| `days` | Every day of the period in order, with `date` and `repositories`, the number of visible repositories that used the version on that day. |

A version that no visible repository used in the period is not listed, and a
Rule Set that none used has no versions. The read changes no stored data.
