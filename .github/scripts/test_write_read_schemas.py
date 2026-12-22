import io
import json
import re
import tarfile
import tempfile
import unittest
from pathlib import Path
from typing import cast

import write_read_schemas as read_schemas

ROOT = Path(__file__).resolve().parents[2]
CONTRACTS = ROOT / "why/contracts"


def unpack(content: bytes) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    with tarfile.open(fileobj=io.BytesIO(content), mode="r:gz") as tar:
        for member in tar.getmembers():
            file = tar.extractfile(member)
            if file is None:
                message = f"{member.name} is not a regular file"
                raise ValueError(message)
            files[member.name] = file.read()
    return files


class ReadSchemasArchiveTest(unittest.TestCase):
    def test_archive_lists_every_schema_of_the_read_api(self) -> None:
        declared = set(re.findall(r"^    schema: (\S+)$", (CONTRACTS / "read/api.yaml").read_text(encoding="utf-8"), re.MULTILINE))
        contracts = re.findall(r"^  - id: (CON-\d{4})$", (CONTRACTS / "read/api.yaml").read_text(encoding="utf-8"), re.MULTILINE)
        files = unpack(read_schemas.archive(CONTRACTS))
        manifest = cast("dict[str, object]", json.loads(files["manifest.json"]))
        mapped = cast("dict[str, str]", manifest["contracts"])
        self.assertEqual(manifest["api"], "API-0002")
        self.assertEqual(set(mapped), set(contracts))
        self.assertEqual({path.removeprefix("read/") for path in mapped.values()}, declared)
        self.assertTrue(set(mapped.values()) <= set(files))

    def test_archive_holds_every_contract_document_of_the_read_api(self) -> None:
        index = (CONTRACTS / "read/api.yaml").read_text(encoding="utf-8")
        contracts = re.findall(r"^  - id: (CON-\d{4})$", index, re.MULTILINE)
        documents = re.findall(r"^    document: (\S+)$", index, re.MULTILINE)
        files = unpack(read_schemas.archive(CONTRACTS))
        self.assertEqual(len(documents), len(contracts))
        for name in (*documents, "README.md"):
            self.assertEqual(files[f"read/{name}"], (CONTRACTS / "read" / name).read_bytes())

    def test_every_reference_resolves_inside_the_archive(self) -> None:
        files = unpack(read_schemas.archive(CONTRACTS))
        self.assertIn("ingest/release-fact.schema.json", files)
        for name, content in files.items():
            if not name.endswith(".schema.json"):
                continue
            for reference in read_schemas.references(cast("object", json.loads(content))):
                if reference:
                    self.assertIn(read_schemas.resolve(CONTRACTS, name, reference), files)

    def test_archive_is_reproducible(self) -> None:
        self.assertEqual(read_schemas.archive(CONTRACTS), read_schemas.archive(CONTRACTS))

    def test_reference_outside_the_contracts_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            contracts = Path(directory)
            (contracts / "read").mkdir()
            _ = (contracts / "read/api.yaml").write_text(
                "id: API-0002\nversion: 1\ncontracts:\n  - id: CON-0001\n    schema: a.schema.json\n"
            )
            _ = (contracts / "read/a.schema.json").write_text('{"$ref": "../../secret.json"}')
            with self.assertRaisesRegex(ValueError, "outside the contracts"):
                _ = read_schemas.archive(contracts)

    def test_missing_referenced_file_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            contracts = Path(directory)
            (contracts / "read").mkdir()
            _ = (contracts / "read/api.yaml").write_text(
                "id: API-0002\nversion: 1\ncontracts:\n  - id: CON-0001\n    schema: a.schema.json\n"
            )
            _ = (contracts / "read/a.schema.json").write_text('{"$ref": "b.schema.json#/x"}')
            with self.assertRaisesRegex(ValueError, "does not exist"):
                _ = read_schemas.archive(contracts)
