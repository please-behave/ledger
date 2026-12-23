"""Run the read benchmark against a PostgreSQL container that it starts and removes with its volume.

Usage: run.py [--keep | --reuse] [benchmark flags]. The seeded data directory is archived in
LEDGER_BENCHMARK_CACHE, by default ledger-benchmark in the XDG cache home. --keep leaves the container
of the checkout running for --reuse, which measures against it again without seeding.
"""

import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from types import FrameType
from typing import cast, final

IMAGE = "postgres:17"
MAJOR = 17
PASSWORD = "benchmark"
DATABASE = "ledger_benchmark"
# The data directory, where the image declares a volume, so that no helper container gets an anonymous one.
DATA = "/var/lib/postgresql/data"
GENERATOR = ("tools/read-benchmark/dataset.rs", "tools/read-benchmark/seed.sql")
PROFILE_FLAGS = (
    "seed",
    "repositories",
    "attestations",
    "results",
    "owners",
    "viewers",
    "access-per-repository",
    "bindings",
    "assignments",
    "classes",
)
TASK_FLAGS = ("--database-url", "--schema", "--setup-only", "--print-profile")
KEEP = "--keep"
REUSE = "--reuse"
SCALE = "--scale"
PROFILE_LABEL = "ledger-benchmark.profile"
SCHEMA = re.compile(r"ledger_benchmark_[0-9a-f]{32}")
READY_SECONDS = 120
GB = 1_000_000_000
# The free space that seeding or restoring needs in the Docker volume: at the scale profile, from
# 10,000 repositories, and below it.
SCALE_REPOSITORIES = 10_000
SCALE_SPACE = 10 * GB
SMALL_SPACE = 2 * GB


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


@dataclass(frozen=True)
class Build:
    """The binaries of one build, which the whole run uses, so that an edit during the run changes nothing."""

    tool: str
    ledger: str


def build() -> Build:
    commit = output("git", "rev-parse", "HEAD")
    dirty = " with uncommitted changes" if output("git", "status", "--porcelain") else ""
    print(f"Commit: {commit}{dirty}", flush=True)
    messages = output(
        "cargo",
        "build",
        "--locked",
        "--release",
        "--example",
        "read-benchmark",
        "--bin",
        "ledger",
        "--message-format=json-render-diagnostics",
    )
    executables: dict[str, str] = {}
    for line in messages.splitlines():
        message = cast("dict[str, object]", json.loads(line))
        if message.get("reason") == "compiler-artifact" and isinstance(executable := message.get("executable"), str):
            executables[Path(executable).name] = executable
    return Build(tool=executables["read-benchmark"], ledger=executables["ledger"])


def profile_name(profile: str) -> str:
    """The profile as part of an archive name, such as seed1-repositories1000-..."""
    words = profile.split()
    return "-".join(f"{flag.removeprefix('--')}{value}" for flag, value in zip(words[::2], words[1::2], strict=True))


def profile_repositories(profile: str) -> int:
    words = profile.split()
    return int(words[words.index("--repositories") + 1])


def cached_archive(repository: Path, profile: str) -> Path:
    """The archive of the profile, named after it and a hash of the dataset generator."""
    configured = os.environ.get("LEDGER_BENCHMARK_CACHE")
    home = os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache"
    cache = Path(configured or Path(home) / "ledger-benchmark").expanduser().resolve()
    if cache.is_relative_to(repository):
        message = "LEDGER_BENCHMARK_CACHE must name a directory outside the repository"
        raise BenchmarkError(message)
    cache.mkdir(parents=True, exist_ok=True)
    generator = hashlib.sha256()
    for path in GENERATOR:
        generator.update(hashlib.sha256(Path(path).read_bytes()).digest())
    return cache / f"{profile_name(profile)}-pg{MAJOR}-{generator.hexdigest()[:16]}.tar.zst"


def replace_older(archive: Path) -> None:
    """Removes the archives of the same profile and PostgreSQL major version from older generators."""
    prefix = archive.name.rsplit("-", 1)[0]
    for older in archive.parent.glob(f"{prefix}-*.tar.zst"):
        if older != archive:
            print(f"read-benchmark: removing the older archive {older.name}", file=sys.stderr)
            older.unlink()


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

    def check_space(self, profile: str) -> None:
        """Stops before seeding or restoring when the Docker volume lacks the space that the profile needs."""
        need = SCALE_SPACE if profile_repositories(profile) >= SCALE_REPOSITORIES else SMALL_SPACE
        report = output(
            "docker",
            "run",
            "--rm",
            "--name",
            f"{self.name}-df",
            "--volume",
            f"{self.name}:{DATA}",
            "--entrypoint",
            "df",
            IMAGE,
            "-Pk",
            DATA,
        )
        free = int(report.splitlines()[-1].split()[3]) * 1024
        if free >= need:
            return
        volumes = [
            volume
            for volume in output("docker", "volume", "ls", "--quiet", "--filter", "name=ledger-benchmark").splitlines()
            if volume != self.name
        ]
        leftovers = f"; leftover benchmark volumes: {', '.join(volumes)}" if volumes else ""
        message = f"the Docker volume has {free / GB:.1f} GB free, and this profile needs {need // GB} GB{leftovers}"
        raise BenchmarkError(message)

    def psql(self, *arguments: str) -> str:
        return output(
            "docker", "exec", self.name, "psql", "--quiet", "--no-psqlrc", "--username", "postgres", "--dbname", DATABASE, *arguments
        )

    def remove(self) -> None:
        helpers = (f"{self.name}-tar", f"{self.name}-df")
        _ = subprocess.run(("docker", "rm", "--force", "--volumes", self.name, *helpers), check=False, capture_output=True)
        _ = subprocess.run(("docker", "volume", "rm", self.name), check=False, capture_output=True)


def benchmark(binaries: Build, container: Container, *arguments: str) -> None:
    run(binaries.tool, "--database-url", container.url, *arguments)


def normalized_profile(binaries: Build, arguments: list[str]) -> str:
    return output(binaries.tool, "--print-profile", *arguments)


def seed(binaries: Build, container: Container, archive: Path, profile: str, arguments: list[str]) -> None:
    docker("volume", "create", container.name)
    container.check_space(profile)
    if archive.exists():
        print(f"read-benchmark: restoring {archive.name}", file=sys.stderr)
        container.restore(archive)
        container.start(profile)
    else:
        container.start(profile)
        benchmark(binaries, container, "--setup-only", *arguments)
        print(f"read-benchmark: archiving the seeded data as {archive.name}", file=sys.stderr)
        docker("stop", "--timeout", "300", container.name)
        container.archive(archive)
        replace_older(archive)
        docker("start", container.name)
        container.wait()


def measure_seeded(binaries: Build, container: Container, arguments: list[str]) -> str:
    """Migrates and analyzes the seeded schema, measures it and returns its name."""
    schema = container.psql(
        "--tuples-only", "--no-align", "--command", r"select nspname from pg_namespace where nspname like 'ledger\_benchmark\_%'"
    )
    if not SCHEMA.fullmatch(schema):
        message = f"expected one benchmark schema, found: {schema!r}"
        raise BenchmarkError(message)
    environment = {**os.environ, "LEDGER_DATABASE_URL": f"{container.url}?options=-c%20search_path%3D{schema}"}
    run(binaries.ledger, "migrate", env=environment)
    _ = container.psql("--command", "vacuum analyze")
    benchmark(binaries, container, "--schema", schema, *arguments)
    return schema


def report_kept(container: Container, schema: str) -> None:
    for line in (
        f"kept the database in container {container.name} for --reuse",
        f"URL: {container.url}",
        f"schema: {schema}",
        f"remove it with: docker rm --force {container.name} && docker volume rm {container.name}",
    ):
        print(f"read-benchmark: {line}", file=sys.stderr)


def reuse(binaries: Build, container: Container, arguments: list[str]) -> None:
    if not container.exists():
        message = "this checkout has no kept database; seed one with --keep first"
        raise BenchmarkError(message)
    profile = container.profile()
    if SCALE in arguments or any(profile_value(name, arguments) for name in PROFILE_FLAGS):
        if normalized_profile(binaries, arguments) != profile:
            message = f"the kept database has the profile {profile}; give no profile flags or these"
            raise BenchmarkError(message)
    else:
        arguments = [*profile.split(), *arguments]
    docker("start", container.name)
    container.wait()
    report_kept(container, measure_seeded(binaries, container, arguments))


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
    binaries = build()
    if reused:
        reuse(binaries, Container(kept_name(repository)), arguments)
        return 0
    profile = normalized_profile(binaries, arguments)
    archive = cached_archive(repository, profile)
    if keep:
        container = Container(kept_name(repository))
        keep_new(container)
    else:
        container = Container(f"ledger-benchmark-{int(time.time())}-{os.getpid()}")
    schema = ""
    try:
        seed(binaries, container, archive, profile, arguments)
        schema = measure_seeded(binaries, container, arguments)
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
