# Canonical policy digest

Start with the complete parsed [policy document](../ingest/policy-document.md).
Remove the top-level `kind` and `format`, and `waivers` when it is empty. A document without a top-level
`version` gets none. Write a top-level version in
two-part form when the patch is zero, so `A.B` and `A.B.0` produce the same
digest. Stage minimum version strings retain their declared spelling.

Sort repository lists, attribute value lists and assignment class lists by
ascending Unicode code point order, comparing strings after the scheme 2 line
ending normalization. Sort the stages of each assignment by ascending date.
Sort assignments lexicographically by Rule Set `(source, path, id)` and the
sorted class list. Break ties by the sequence of sorted stage
`(date, minimum_version)` pairs. Sort waivers by repository, then by Rule Set
`(source, path, id)`. Compare strings in these ordering keys after
the scheme 2 line ending normalization.

Serialize the resulting object using the [scheme 2 JSON rules](digest.md),
including line ending normalization, recursively sorted object keys and
compact UTF-8 JSON. Hash those bytes with SHA-256 and prefix the lowercase
hexadecimal digest with `v2:sha256:`. The outer request fields are outside
the digest. The [vectors](policy-vectors.json) give parsed documents and their
expected digests.
