"""Write the read API's JSON schemas and contract documents as one archive with a manifest of contract IDs."""

import gzip
import io
import json
import re
import sys
import tarfile
from pathlib import Path, PurePosixPath
from typing import cast

API_DIRECTORY = "read"
CONTRACT = re.compile(r"^  - id: (CON-\d{4})$")
SCHEMA = re.compile(r"^    schema: (\S+)$")
DOCUMENT = re.compile(r"^    document: (\S+)$")
API_ID = re.compile(r"^id: (API-\d{4})$")
API_VERSION = re.compile(r"^version: (\d+)$")
MANIFEST = "manifest.json"
OVERVIEW = f"{API_DIRECTORY}/README.md"
ARGUMENT_COUNT = 3


def read_index(contracts: Path) -> tuple[str, int, dict[str, str], set[str]]:
    """The API ID, its compatibility version, the schema file of each contract that has one and the contract documents."""
    api_id = version = None
    schemas: dict[str, str] = {}
    documents: set[str] = set()
    contract = None
    for line in (contracts / API_DIRECTORY / "api.yaml").read_text(encoding="utf-8").splitlines():
        if match := API_ID.match(line):
            api_id = match[1]
        elif match := API_VERSION.match(line):
            version = int(match[1])
        elif match := CONTRACT.match(line):
            contract = match[1]
        elif (match := SCHEMA.match(line)) and contract:
            schemas[contract] = f"{API_DIRECTORY}/{match[1]}"
        elif match := DOCUMENT.match(line):
            documents.add(f"{API_DIRECTORY}/{match[1]}")
    if api_id is None or version is None or not schemas:
        message = "The API index has no ID, version or schema"
        raise ValueError(message)
    return api_id, version, schemas, documents


def references(schema: object) -> set[str]:
    """The files that a schema references, without their fragments."""
    if isinstance(schema, dict):
        found = {
            value.split("#", 1)[0] for key, value in cast("dict[str, object]", schema).items() if key == "$ref" and isinstance(value, str)
        }
        return found.union(*(references(value) for value in cast("dict[str, object]", schema).values()))
    if isinstance(schema, list):
        listed: set[str] = set()
        listed.update(*(references(value) for value in cast("list[object]", schema)))
        return listed
    return set()


def resolve(contracts: Path, source: str, reference: str) -> str:
    parts: list[str] = []
    for part in (*PurePosixPath(source).parent.parts, *PurePosixPath(reference).parts):
        if part == "..":
            if not parts:
                message = f"{source} references {reference} outside the contracts"
                raise ValueError(message)
            _ = parts.pop()
        elif part != ".":
            parts.append(part)
    name = "/".join(parts)
    if not (contracts / name).is_file():
        message = f"{source} references {reference}, which does not exist"
        raise ValueError(message)
    return name


def collect(contracts: Path, roots: set[str]) -> dict[str, bytes]:
    """The schema files and every file they reference, transitively."""
    files: dict[str, bytes] = {}
    pending = sorted(roots)
    while pending:
        name = pending.pop()
        if name in files:
            continue
        files[name] = (contracts / name).read_bytes()
        pending += [
            resolve(contracts, name, reference) for reference in sorted(references(cast("object", json.loads(files[name])))) if reference
        ]
    return files


def archive(contracts: Path) -> bytes:
    api_id, version, schemas, documents = read_index(contracts)
    files = collect(contracts, set(schemas.values()))
    files.update({name: (contracts / name).read_bytes() for name in documents | {OVERVIEW}})
    manifest = {"api": api_id, "version": version, "contracts": dict(sorted(schemas.items()))}
    files[MANIFEST] = (json.dumps(manifest, indent=2) + "\n").encode()
    buffer = io.BytesIO()
    with (
        gzip.GzipFile(fileobj=buffer, mode="wb", mtime=0) as compressed,
        tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as tar,
    ):
        for name, content in sorted(files.items()):
            member = tarfile.TarInfo(name)
            member.size = len(content)
            member.mode = 0o644
            tar.addfile(member, io.BytesIO(content))
    return buffer.getvalue()


def main(argv: list[str]) -> int:
    if len(argv) != ARGUMENT_COUNT:
        print("usage: write_read_schemas.py <contracts directory> <archive>", file=sys.stderr)
        return 2
    output = Path(argv[2])
    output.parent.mkdir(parents=True, exist_ok=True)
    _ = output.write_bytes(archive(Path(argv[1])))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except Exception as error:  # A crash is a technical failure, never a FAIL verdict.
        print(f"ERROR: {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(2)
