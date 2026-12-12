# Request correlation

Every request of the Ingest API and the [Read API](../read/api.yaml) may carry
the request header `X-Request-Id` with the ID its caller assigned to the
request (why:DEC-0038). The health probes take no request ID.

The value is valid when the request carries exactly one such header and its
value is a UUID in hyphenated hexadecimal form, of any version. The ledger then
handles the request under that ID. When the header is absent, repeated or
malformed, the ledger generates a UUID version 7 instead.

The header only correlates log lines. It never changes a status, a body or any
other behavior of a request, and the ledger does not return it in a response.
