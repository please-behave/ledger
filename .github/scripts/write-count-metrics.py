"""Write lines of code and test counts as metrics for the Statistics workflow."""

import json
import re
import sys
from pathlib import Path
from typing import cast

RESULT = re.compile(r"^test result: \w+\. (?P<passed>\d+) passed; (?P<failed>\d+) failed;", re.MULTILINE)
ARGUMENT_COUNT = 4


def lines_of_code(scc_report: list[dict[str, int]]) -> int:
    return sum(language["Code"] for language in scc_report)


def test_count(output: str) -> int:
    results = [(int(match["passed"]), int(match["failed"])) for match in RESULT.finditer(output)]
    if not results:
        message = "The test output has no test results"
        raise ValueError(message)
    if any(failed for _, failed in results):
        message = "The test output reports failed tests"
        raise ValueError(message)
    return sum(passed for passed, _ in results)


def write_metrics(scc_path: Path, test_output_path: Path, output_dir: Path) -> None:
    scc_report = cast("list[dict[str, int]]", json.loads(scc_path.read_text(encoding="utf-8")))
    metrics = {
        "loc": ("LOC", "loc", lines_of_code(scc_report)),
        "tests": ("tests", "tests", test_count(test_output_path.read_text(encoding="utf-8"))),
    }
    output_dir.mkdir(parents=True, exist_ok=True)
    for metric_id, (label, kind, value) in metrics.items():
        metric = {"id": metric_id, "label": label, "value": value, "kind": kind, "badge": True}
        _ = (output_dir / f"{metric_id}.json").write_text(json.dumps(metric, indent=2) + "\n", encoding="utf-8")


def main(argv: list[str]) -> int:
    if len(argv) != ARGUMENT_COUNT:
        print("Usage: write-count-metrics.py <scc.json> <test-output.txt> <output-dir>", file=sys.stderr)
        return 2
    write_metrics(Path(argv[1]), Path(argv[2]), Path(argv[3]))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except Exception as error:  # A crash is a technical failure, never a FAIL verdict.
        print(f"ERROR: {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(2)
