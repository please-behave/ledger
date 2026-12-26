# Platform sync

Collectors send a completed sync to the ledger with
`POST /v1/facts/platform-syncs` on the internal network. The ledger owns
this contract. The first producer is `github-collector`. The gateway must
not forward this route. The ledger trusts the collector's sender label
inside the private network (why:DEC-0007, why:DEC-0024).

The `/v1/` prefix declares the compatibility version in
[api.yaml](api.yaml). The [request schema](platform-sync.schema.json)
defines the JSON body. The body limit is 16 MiB (16,777,216 bytes).
The ledger rejects duplicate JSON keys.

## Scope and identity

One request reports one platform, host and scope. A scope is `owner/*`
for every repository of that owner, or `owner/name` for one repository.
A collector with multiple scopes submits a complete snapshot for each
scope. Omit a submission when the platform read for that scope failed.
An empty inventory declares that the completed sync found no repositories
in its scope.

The repository key is `host/owner/name`, the normalized Git identity
used by attestations (why:DEC-0010). Submit a host without a scheme, user
information or port and repository names without a transport suffix.
The ledger qualifies this key by platform and lowercases the host, the
scope and the repository names for every platform
([repository identities](../README.md#repository-identities)), so entries
that differ only in case are duplicates.

## Inventory, heads and heartbeat

- `inventory` lists every repository found in the scope exactly once,
  with its name, default branch, archive and fork flags, and the
  platform's last-activity time. Use `null` when that time is unavailable.
  The ledger keeps one inventory row per repository, with the
  first and last completion times at which it was seen. A newer sighting
  replaces the repository attributes and records its sender.
  The first completed omission after a sighting marks the row gone at
  that sync's completion time and records the omission's sender. A
  sighting at or after that omission clears it unless a later accepted
  sync already omitted the repository. A sighting takes precedence over
  an omission with the same completion time. For late sightings from
  an overlapping scope, the ledger checks the covering heartbeats it
  still has and preserves any earlier omission already on the row.
- An inventory entry may carry `access`, the users with access to that
  repository as read from the platform (why:DEC-0069). It holds `coverage`,
  `all` when `users` lists every collaborator and `administrators` when it
  lists only the administrators, the `read_at` time and `users`. Each user
  has a positive integer `id`, a `permission` of `pull`, `triage`, `push`,
  `maintain` or `admin`, and an `administrator` flag. `read_at` follows the
  timestamp convention below and must not be after `completed_at`. A user
  appears once per repository. An entry without `access` leaves the stored
  access unchanged. An entry with an empty `users` list removes the stored
  users and records the read. The ledger replaces the access of a
  repository as a whole and stores its coverage and `read_at`. It ignores
  access whose `read_at` is not later than the stored one.
- An inventory entry may carry `public`, a boolean saying whether the
  repository is public (why:DEC-0069). Internal repositories are not public.
  A newer sighting that carries it replaces the stored value. An entry
  without `public` leaves the stored value unchanged, and a repository with
  no stored value is treated as not public. A value that is not a boolean
  is rejected.
- An inventory entry may carry `ownership_file`, the repository-relative path
  of the CODEOWNERS file on the default branch: `.github/CODEOWNERS`,
  `CODEOWNERS` or `docs/CODEOWNERS`, or `null` when none of them exists. Any
  other value, an empty string and any other type are rejected. A newer
  sighting that carries it replaces the stored value, `null` included. An
  entry without `ownership_file` leaves the stored value unchanged, so that
  collectors that do not report it keep working.
- An owner-scope sync (`owner/*`) may carry `owner_administrators`, the
  administrators of the owner as read from the platform (why:DEC-0043). It
  holds `coverage`, `known` or `unknown`, and the `read_at` time. A `known`
  list carries `users`, up to 10,000 distinct positive integer user IDs; an
  `unknown` list, sent when the collector could not read the administrators,
  carries none. `read_at` follows the timestamp convention below and must not
  be after `completed_at`. A sync of a single repository must not carry the
  list. A sync without it leaves the stored list unchanged, so older
  collectors keep working. The ledger replaces the list of an owner as a
  whole, including an `unknown` one that removes the stored users, and
  ignores a list whose `read_at` is not later than the stored one.
- An inventory entry may carry `platform_id`, the positive integer under which
  the platform keeps the repository across renames and transfers
  (why:DEC-0081). It tells the ledger which repository the entry reports. A
  known number under a new name renames its repository, which keeps its
  history, and the former name still
  [leads to it](../README.md#names-of-repositories). A name reported with
  another number than before belongs to another repository from then on: that
  one starts without history, and the earlier one is deleted and keeps its own.
  A sighting older than the current name does not change the name. An entry
  without `platform_id` reports the repository its name leads to, so older
  collectors keep working, but renames cannot be recognized.
- An inventory entry may carry `properties`, the repository's custom
  property values as read from the platform (why:DEC-0066). It maps a
  property name to a text or a list of texts. Names and texts hold 1 to 75
  characters, a list up to 200 distinct texts and a mapping up to 100
  properties. Leave out a property without a value. An empty mapping states
  that the repository has none. The ledger sorts the texts of a list.
  An owner-scope sync (`owner/*`) may carry `properties_unknown`, always
  `true`, when the collector could not read the properties of the scope. It
  states that the properties of every inventory entry are unknown and no
  entry may then carry `properties`. A sync of a single repository must not
  carry it. An entry without `properties` in a sync without
  `properties_unknown` leaves the stored values unchanged. The ledger keeps
  per repository the current mapping, the time since which it holds and
  whether it is known. Unknown values are stored as an empty mapping. The
  completion time of the sync is the observation time. Values from a sync
  that did not complete after the time since which the stored mapping holds
  are ignored. A history row with the observation time is appended only
  when the mapping or its coverage changed.
- `heads` lists the first or changed default-branch head observed for
  each repository during the sync. A head must name a repository in
  `inventory` and match its default branch. The commit ID is full-length
  hexadecimal and is stored in lowercase. Include its commit time and
  the time of observation, which must be at or before sync completion.
  For each reported head, the ledger finds the stored observation for
  the same repository and branch with the latest strictly
  earlier observation time. If several observations share that earlier
  time, the highest commit ID sorts first. The ledger skips the head if
  the commit matches that predecessor. Otherwise it appends the head
  with its receipt time and sender, including when a branch returns to
  an earlier commit. Retrying a stored observation with the same
  repository, branch, commit and observation time preserves
  the original observation and receipt. Late reports use the same
  comparison and leave stored observations intact. Inserting a late
  observation before a stored observation of the same commit can
  therefore leave consecutive observations of that commit in the history.
- The heartbeat is the sender, qualified scope and `completed_at`.
  The ledger stores only the latest completion for each sender and
  scope. A request with the same or an older completion for that sender
  and scope succeeds as a no-op. Reuse the original completion and
  observation times on retry.

`completed_at`, non-null `last_activity_at`, `read_at` (also of the owner
administrators), `committed_at` and
`observed_at` must follow the shared timestamp convention in
[why:DEC-0027](https://github.com/please-behave/why/blob/main/why/decisions/DEC-0027.yaml).
Send RFC 3339 UTC with a literal `Z` suffix and up to six fractional
digits. The ledger rejects numeric offsets, including `+00:00`.

Inventory updates, omissions, access, owner administrators, properties,
heads and the heartbeat commit together.

| Status | Meaning |
| --- | --- |
| `204 No Content` | The sync was recorded or an equal or newer sync from the same sender and scope was already recorded. |
| `400 Bad Request` | The body or facts violate the contract. |
| `413 Payload Too Large` | The body exceeds the size limit. |
| `500 Internal Server Error` | The ledger could not store the sync. |
