"""Compare release binaries on macOS or Linux; see docs/ARCHITECTURE.md."""

import argparse
import os
from hashlib import md5
from pathlib import Path
import re
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter


def workloads(root, binary, env):
    def project(name, gems='gem "widget"\n'):
        path = root / name
        path.mkdir()
        (path / "Gemfile").write_text(gems)
        return path

    for n in (2000, 8000):
        path = project(f"shifts-{n}")
        (path / "app.rb").write_text("items = []\n" + "".join(
            f"items <<Item{i}\n" for i in range(n)))
        yield path.name, path, ["--no-cache"], "scan_source_tree"

    path = project("evidence")
    models = path / "app/models"
    models.mkdir(parents=True)
    body = "".join(f"Widget::Service{i}.call\n" for i in range(40))
    for i in range(2000):
        (models / f"account_model_{i:04}.rb").write_text(body)
    yield "text-cold", path, ["--no-cache"], "rematch_unresolved"
    yield "cache-fill", path, [], "cache_save"
    yield "text-warm", path, [], "scan_source_tree"
    yield "json-warm", path, ["-o", "json"], "output"
    yield "verbose-warm", path, ["-v"], "output"
    baseline = root / "baseline.json"
    with baseline.open("wb") as out:
        subprocess.run([binary, "-q", "--no-cache", "-o", "json", path],
                       env=env, stdout=out, stderr=subprocess.PIPE, check=True)
    yield "diff-only", project("diff"), ["--diff", baseline, "--no-cache"], None
    (path / "Gemfile").write_text('gem "other"\n')
    yield "no-hits-warm", path, [], "scan_source_tree"
    (path / "packages/local/lib").mkdir(parents=True)
    (path / "Gemfile").write_text('gem "other"\ngem "local", path: "packages/local"\n')
    yield "path-gem-warm", path, [], "scan_source_tree"

    path = project("scripts")
    (path / "bin").mkdir()
    for i in range(32):
        (path / "bin" / f"task{i}").write_bytes(b"#" + b" " * (1024**2 - 2) + b"\n")
    yield "scripts-32MiB", path, ["--no-cache"], "scan_source_tree"
    for script in (path / "bin").iterdir():
        script.unlink()
    with (path / "bin/tool").open("wb") as binary_file:
        binary_file.truncate(64 * 1024**2)
    yield "binary-64MiB", path, ["--no-cache"], "scan_source_tree"

    path = project("yaml")
    for i in range(4):
        (path / f"recorded{i}.yml").write_text("- body: recorded\n" * 2**20)
    for i in range(400):
        (path / f"locale{i}.yml").write_text(
            "en:\n" + "  name: This field is required\n" * 1000)
    yield "yaml-data", path, ["--no-cache"], "scan_source_tree"

    path = project("uploads")
    (path / "config").mkdir()
    (path / "config/storage.yml").write_text("local:\n  service: Disk\n")
    for i in range(4000):
        key = md5(str(i).encode()).hexdigest()[:28]
        upload = path / "storage" / key[:2] / key[2:4] / key
        upload.parent.mkdir(parents=True, exist_ok=True)
        upload.write_bytes(b"\x89PNG")
    yield "uploads-warm", path, [], "scan_source_tree"

    path = project("native")
    (path / "Gemfile.lock").write_text(
        "GEM\n  specs:\n    widget (1.0.0-x86_64-linux)\n")
    yield "native-lock", path, ["--no-cache"], None

    path = project("prefixes", "".join(
        f'gem "tool{i}", require: "extras/entry{i}"\n' for i in range(8000)))
    (path / "app.rb").write_text("".join(
        f'require "extras/entry{i}"\n' for i in range(8000)))
    yield "shared-prefix", path, ["--no-cache"], "match_gem_usage"

    path = project("monorepo")
    gems = [f"tool{i}" for i in range(100)]
    for i in range(2):
        (path / f"Gemfile{i}").write_text("".join(f'gem "{gem}"\n' for gem in gems))
        (path / f"Gemfile{i}.lock").write_text("GEM\n  specs:\n" + "".join(
            f"    {gem} ({i+1}.0)\n" for gem in gems))
        for gem in gems:
            lib = root / f"gems/{gem}-{i+1}.0/lib"
            lib.mkdir(parents=True)
            (lib / f"{gem}_entry{i}.rb").touch()
    (path / "app.rb").write_text("".join(f'require "{gem}_entry0"\n' for gem in gems))
    yield "monorepo", path, ["--gemfile", "Gemfile0", "--gemfile", "Gemfile1"], "scripts+resolve"


def measure(cmd, env, stage):
    mac = sys.platform == "darwin"
    timer = ["/usr/bin/time", "-l"] if mac else ["/usr/bin/time", "-f", "%M maximum resident"]
    start = perf_counter()
    result = subprocess.run(timer + cmd, env=env, stdout=subprocess.DEVNULL,
                            stderr=subprocess.PIPE, text=True, check=True)
    wall = (perf_counter() - start) * 1000
    rss = int(re.search(r"(\d+)\s+maximum resident", result.stderr)[1])
    times = dict(re.findall(r"(\S+)\s+([\d.]+)ms", result.stderr))
    return wall, rss / (1024**2 if mac else 1024), float(times["parse_gemfile"]), float(times[stage]) if stage else wall


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--jobs", type=int, help="threads, instead of each binary's default")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    with TemporaryDirectory() as tmp:
        env = dict(os.environ, GEM_HOME=tmp, GEM_PATH=tmp, BENCH="1")
        env.pop("BUNDLE_PATH", None)
        print("case,binary,wall_ms,peak_MiB,parse_ms,stage,stage_ms")
        for name, path, opts, stage in workloads(Path(tmp), args.binaries[0], env):
            for binary in args.binaries:
                jobs = ["-j", str(args.jobs)] if args.jobs else []
                cmd = [binary, "-q", *jobs, "--fail-on", "none", *opts, path]
                (path / ".unused_gems_cache").unlink(missing_ok=True)
                measure(cmd, env, stage)
                samples = []
                for _ in range(args.runs):
                    if name == "cache-fill":
                        (path / ".unused_gems_cache").unlink()
                    samples.append(measure(cmd, env, stage))
                wall, rss, parse, part = map(median, zip(*samples))
                print(f"{name},{binary.name},{wall:.2f},{rss:.2f},{parse:.2f},{stage or 'total'},{part:.2f}")


if __name__ == "__main__":
    main()
