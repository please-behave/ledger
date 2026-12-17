"""Run the read benchmark against a PostgreSQL container that it starts and removes with its volume.

Usage: run.py [--keep | --reuse] [benchmark flags]. LEDGER_BENCHMARK_CACHE names a directory outside
the repository for archives of the seeded data directory. --keep leaves the container of the checkout
running for --reuse, which measures against it again without seeding.
"""

import hashlib
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path
from types import FrameType
from typing import final

IMAGE = "postgres:17"
MAJOR = 17
PASSWORD = "benchmark"
DATABASE = "ledger_benchmark"
# The data directory, where the image declares a volume, so that no helper container gets an anonymous one.
DATA = "/var/lib/postgresql/data"
GENERATOR = ("tools/read-benchmark/dataset.rs", "tools/read-benchmark/seed.sql")
# The profile flags in the order of the archive name, each with its short name.
PROFILE_FLAGS = (
    ("seed", "seed"),
    ("repositories", "r"),
    ("attestations", "a"),
    ("results", "res"),
    ("owners", "o"),
    ("viewers", "v"),
    ("access-per-repository", "c"),
    ("bindings", "b"),
    ("assignments", "as"),
    ("classes", "cl"),
)
TASK_FLAGS = ("--database-url", "--schema", "--setup-only", "--print-profile")
KEEP = "--keep"
REUSE = "--reuse"
PROFILE_LABEL = "ledger-benchmark.profile"
SCHEMA = re.compile(r"ledger_benchmark_[0-9a-f]{32}")
READY_SECONDS = 120


class BenchmarkError(Exception):
    pass


def output(*command: str) -> str:
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout.strip()


def run(*command: str, env: dict[str, str] | None = None) -> None:
    _ = subprocess.run(command, check=True, env=env)


def docker(*arguments: str) -> None:
    _ = subprocess.run(("docker", *arguments), check=True, stdout=subprocess.DEVNULL)


def profile_value(name: str, arguments: list[str]) -> str:
    value = ""
    for index, argument in enumerate(arguments):
        if argument == f"--{name}" and index + 1 < len(arguments):
            value = arguments[index + 1]
        elif argument.startswith(f"--{name}="):
            value = argument.split("=", 1)[1]
    return value


def fingerprint(arguments: list[str]) -> str:
    parts = [f"{short}{value}" for name, short in PROFILE_FLAGS if (value := profile_value(name, arguments))]
    commit = output("git", "log", "-1", "--format=%H", "--", *GENERATOR)
    return "-".join([*parts, f"pg{MAJOR}", commit[:7]])


def cached_archive(repository: Path, arguments: list[str]) -> Path | None:
    directory = os.environ.get("LEDGER_BENCHMARK_CACHE")
    if not directory:
        return None
    cache = Path(directory).expanduser().resolve()
    if cache.is_relative_to(repository):
        message = "LEDGER_BENCHMARK_CACHE must name a directory outside the repository"
        raise BenchmarkError(message)
    if output("git", "status", "--porcelain", "--", *GENERATOR):
        print("read-benchmark: the dataset generator has uncommitted changes, so nothing is cached", file=sys.stderr)
        return None
    cache.mkdir(parents=True, exist_ok=True)
    return cache / f"{fingerprint(arguments)}.tar.zst"


def kept_name(repository: Path) -> str:
    """The name of the one kept container of a checkout."""
    return f"ledger-benchmark-kept-{hashlib.sha256(str(repository).encode()).hexdigest()[:12]}"


@final
class Container:
    def __init__(self, name: str) -> None:
        self.name = name
        self.url = ""

    def exists(self) -> bool:
        return subprocess.run(("docker", "container", "inspect", self.name), check=False, capture_output=True).returncode == 0

    def profile(self) -> str:
        return output("docker", "container", "inspect", "--format", f'{{{{index .Config.Labels "{PROFILE_LABEL}"}}}}', self.name)

    def start(self, profile: str) -> None:
        docker(
            "run",
            "--detach",
            "--name",
            self.name,
            "--label",
            f"{PROFILE_LABEL}={profile}",
            "--env",
            f"POSTGRES_PASSWORD={PASSWORD}",
            "--env",
            f"POSTGRES_DB={DATABASE}",
            "--publish",
            "127.0.0.1::5432",
            "--volume",
            f"{self.name}:{DATA}",
            IMAGE,
        )
        self.wait()

    def wait(self) -> None:
        ready = ("docker", "exec", self.name, "pg_isready", "--quiet", "--host", "127.0.0.1", "--username", "postgres")
        for _ in range(READY_SECONDS):
            if subprocess.run(ready, check=False).returncode == 0:
                port = output("docker", "port", self.name, "5432/tcp").splitlines()[0].rsplit(":", 1)[1]
                self.url = f"postgres://postgres:{PASSWORD}@127.0.0.1:{port}/{DATABASE}"
                return
            time.sleep(1)
        message = "PostgreSQL did not become ready"
        raise BenchmarkError(message)

    def tar(self, *arguments: str) -> list[str]:
        return [
            "docker",
            "run",
            "--rm",
            "--interactive",
            "--entrypoint",
            "tar",
            "--name",
            f"{self.name}-tar",
            "--volume",
            f"{self.name}:{DATA}",
            IMAGE,
            "--numeric-owner",
            "-C",
            DATA,
            *arguments,
        ]

    def restore(self, archive: Path) -> None:
        with subprocess.Popen(("zstd", "--decompress", "--stdout", "--quiet", str(archive)), stdout=subprocess.PIPE) as source:
            extracted = subprocess.run(self.tar("-x"), stdin=source.stdout, check=False).returncode
        if source.returncode or extracted:
            message = f"cannot restore {archive.name}"
            raise BenchmarkError(message)

    def archive(self, archive: Path) -> None:
        partial = archive.with_name(f"{archive.name}.partial-{os.getpid()}")
        try:
            with subprocess.Popen(self.tar("-c", "."), stdout=subprocess.PIPE) as source:
                compressed = subprocess.run(
                    ("zstd", "--threads=0", "--quiet", "-o", str(partial)), stdin=source.stdout, check=False
                ).returncode
            if source.returncode or compressed:
                message = f"cannot archive {archive.name}"
                raise BenchmarkError(message)
            _ = partial.replace(archive)
        finally:
            partial.unlink(missing_ok=True)

    def psql(self, *arguments: str) -> str:
        return output(
            "docker", "exec", self.name, "psql", "--quiet", "--no-psqlrc", "--username", "postgres", "--dbname", DATABASE, *arguments
        )

    def remove(self) -> None:
        _ = subprocess.run(("docker", "rm", "--force", "--volumes", self.name, f"{self.name}-tar"), check=False, capture_output=True)
        _ = subprocess.run(("docker", "volume", "rm", self.name), check=False, capture_output=True)


TOOL = ("cargo", "run", "--quiet", "--locked", "--release", "--example", "read-benchmark", "--")


def benchmark(container: Container, *arguments: str) -> None:
    run(*TOOL, "--database-url", container.url, *arguments)


def normalized_profile(arguments: list[str]) -> str:
    return output(*TOOL, "--print-profile", *arguments)


def seed(container: Container, archive: Path | None, profile: str, arguments: list[str]) -> None:
    docker("volume", "create", container.name)
    if archive and archive.exists():
        print(f"read-benchmark: restoring {archive.name}", file=sys.stderr)
        container.restore(archive)
        container.start(profile)
    else:
        container.start(profile)
        benchmark(container, "--setup-only", *arguments)
        if archive:
            print(f"read-benchmark: archiving the seeded data as {archive.name}", file=sys.stderr)
            docker("stop", "--timeout", "300", container.name)
            container.archive(archive)
            docker("start", container.name)
            container.wait()


def measure_seeded(container: Container, arguments: list[str]) -> str:
    """Migrates and analyzes the seeded schema, measures it and returns its name."""
    schema = container.psql(
        "--tuples-only", "--no-align", "--command", r"select nspname from pg_namespace where nspname like 'ledger\_benchmark\_%'"
    )
    if not SCHEMA.fullmatch(schema):
        message = f"expected one benchmark schema, found: {schema!r}"
        raise BenchmarkError(message)
    environment = {**os.environ, "LEDGER_DATABASE_URL": f"{container.url}?options=-c%20search_path%3D{schema}"}
    run("cargo", "run", "--quiet", "--locked", "--release", "--bin", "ledger", "--", "migrate", env=environment)
    _ = container.psql("--command", "vacuum analyze")
    benchmark(container, "--schema", schema, *arguments)
    return schema


def report_kept(container: Container, schema: str) -> None:
    for line in (
        f"kept the database in container {container.name} for --reuse",
        f"URL: {container.url}",
        f"schema: {schema}",
        f"remove it with: docker rm --force {container.name} && docker volume rm {container.name}",
    ):
        print(f"read-benchmark: {line}", file=sys.stderr)


def reuse(container: Container, arguments: list[str]) -> None:
    if not container.exists():
        message = "this checkout has no kept database; seed one with --keep first"
        raise BenchmarkError(message)
    profile = container.profile()
    if any(profile_value(name, arguments) for name, _ in PROFILE_FLAGS):
        if normalized_profile(arguments) != profile:
            message = f"the kept database has the profile {profile}; give no profile flags or these"
            raise BenchmarkError(message)
    else:
        arguments = [*profile.split(), *arguments]
    docker("start", container.name)
    container.wait()
    report_kept(container, measure_seeded(container, arguments))


def keep_new(container: Container) -> None:
    if container.exists():
        print(f"read-benchmark: replacing the kept database {container.name}", file=sys.stderr)
        container.remove()


def terminate(_signal: int, _frame: FrameType | None) -> None:
    raise SystemExit(143)


def main(arguments: list[str]) -> int:
    _ = signal.signal(signal.SIGTERM, terminate)
    repository = Path(output("git", "rev-parse", "--show-toplevel")).resolve()
    os.chdir(repository)
    for argument in arguments:
        if argument.split("=", 1)[0] in TASK_FLAGS:
            message = f"{argument} is set by the task; use the manual command of the README for an existing database"
            raise BenchmarkError(message)
    keep, reused = KEEP in arguments, REUSE in arguments
    arguments = [argument for argument in arguments if argument not in (KEEP, REUSE)]
    run("cargo", "build", "--locked", "--release", "--example", "read-benchmark", "--bin", "ledger")
    if reused:
        reuse(Container(kept_name(repository)), arguments)
        return 0
    archive = cached_archive(repository, arguments)
    profile = normalized_profile(arguments)
    if keep:
        container = Container(kept_name(repository))
        keep_new(container)
    else:
        container = Container(f"ledger-benchmark-{int(time.time())}-{os.getpid()}")
    schema = ""
    try:
        seed(container, archive, profile, arguments)
        schema = measure_seeded(container, arguments)
    finally:
        if keep and schema:
            report_kept(container, schema)
        else:
            container.remove()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode or 1)
    except BenchmarkError as error:
        print(f"read-benchmark: {error}", file=sys.stderr)
        sys.exit(2)
