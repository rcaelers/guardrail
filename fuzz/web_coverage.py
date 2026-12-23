"""Measure regular tests and REST corpus replay against one production line map."""

import argparse
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from seeds import seeds

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "src/web/server/src"
OUTPUT = ROOT / "target/web-coverage"
REST = {"routes/db_api.rs", "routes/invite.rs"}
# Minimum percentages for the whole server and the REST subset respectively.
MINIMUM = {"regular": (80, 90), "fuzz": (80, 85)}


def llvm_tools():
    libdir = subprocess.check_output(
        ["rustc", "+nightly", "--print", "target-libdir"], text=True
    ).strip()
    candidates = [Path(libdir).parent / "bin", Path("/opt/homebrew/opt/llvm/bin")]
    if os.getenv("LLVM_BIN"):
        candidates = [Path(os.environ["LLVM_BIN"])]
    for directory in candidates:
        if all((directory / tool).is_file() for tool in ("llvm-cov", "llvm-profdata")):
            return directory
    sys.exit("Install rustup component add llvm-tools-preview --toolchain nightly or set LLVM_BIN")


def build(tmp, package, name, *options, test=False):
    # Keep build scripts and proc macros out of both suites' profiles.
    env = os.environ.copy()
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    flags = "-Znext-solver=no -Cinstrument-coverage"
    if sys.platform == "linux" and shutil.which("mold"):
        flags += " -Clink-arg=-fuse-ld=mold"
    env.update(RUSTFLAGS=flags, CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0",
               LLVM_PROFILE_FILE=str(tmp / "build-%m-%p.profraw"))
    env.setdefault("CARGO_TARGET_DIR", str(OUTPUT / "build"))
    command = ["cargo", "+nightly", "test" if test else "build", "--locked",
               "--message-format=json-render-diagnostics", "-p", package, *options]
    result = subprocess.check_output(command, env=env, text=True)
    for line in result.splitlines():
        item = json.loads(line)
        if item.get("executable") and item["target"]["name"] == name:
            return item["executable"]
    sys.exit(f"Cargo did not produce {name}")


def line_map(llvm, executable, profile=None):
    """Deduplicate generic instantiations and retain zero-hit production lines."""
    sources = sorted(p for p in SOURCE.rglob("*.rs")
                     if not {"tests", "bin", "tests.rs"}.intersection(p.relative_to(SOURCE).parts))
    command = [llvm / "llvm-cov", "export", executable, "--format=lcov", "--skip-branches",
               f"--instr-profile={profile}" if profile else "--empty-profile", "--sources", *sources]
    report = subprocess.check_output(command, text=True)
    result = set()
    for line in report.splitlines():
        if line.startswith("SF:"):
            path = Path(line[3:]).relative_to(SOURCE).as_posix()
        elif line.startswith("DA:"):
            number, count, *_ = line[3:].split(",")
            if profile is None or int(count) > 0:
                result.add((path, int(number)))
    return result


def production_lines(llvm, executable):
    lines = line_map(llvm, executable)
    # LLVM spans the entire struct literal, including the disabled test field.
    # Locate the initializer by source content so edits cannot shift the exclusion.
    filename = "identity_http.rs"
    source = (SOURCE / filename).read_text().splitlines()
    for i, line in enumerate(source):
        if line.strip() == "provider: None," and "rest-fuzz" in source[i - 1]:
            lines.difference_update({(filename, i), (filename, i + 1)})
    return lines


def measure(llvm, tmp, suite, executable, run):
    directory = tmp / suite
    directory.mkdir()
    run(dict(os.environ, LLVM_PROFILE_FILE=str(directory / "%m-%p.profraw")))
    raw = sorted(directory.glob("*.profraw"))
    if not raw:
        raise RuntimeError(f"No LLVM profiles recorded for {suite}")
    profile = directory / "suite.profdata"
    subprocess.run([llvm / "llvm-profdata", "merge", "-sparse", *raw,
                    "-o", profile], check=True)
    return line_map(llvm, executable, profile)


def replay(executable, tmp, env, jobs, corpus):
    inputs = set(seeds())
    if corpus:
        inputs.update(p.read_bytes() for p in corpus.iterdir() if p.is_file())
    directory = tmp / "seeds"
    directory.mkdir()
    files = []
    for i, data in enumerate(sorted(inputs)):
        path = directory / (data.hex() if 0 < len(data) <= 64 else f"input-{i}")
        path.write_bytes(data)
        files.append(path)
    print(f"Replaying {len(files)} distinct fuzz inputs with {jobs} workers", flush=True)

    def worker(index):
        # Explicit files select libFuzzer's fixed-input mode. Bound argv even
        # when replaying a large local corpus. Each process has its own profile.
        batch = files[index::jobs]
        for start in range(0, len(batch), 500):
            args = [executable, "-timeout=120", f"-artifact_prefix={OUTPUT}/",
                    *batch[start:start + 500]]
            result = subprocess.run(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            if result.returncode:
                last_input = result.stdout.rfind(b"Running: ")
                sys.stderr.buffer.write(result.stdout[max(0, last_input):])
                raise RuntimeError(f"Corpus replay exited with status {result.returncode}")

    with ThreadPoolExecutor(jobs) as pool:
        list(pool.map(worker, range(jobs)))


def write_lcov(path, base, hits):
    """Write binary hit counts over exactly the same files and lines for each suite."""
    with path.open("w") as out:
        for name in sorted({name for name, _ in base}):
            numbers = sorted(n for file, n in base if file == name)
            print(f"SF:{(SOURCE / name).relative_to(ROOT)}", file=out)
            for n in numbers:
                print(f"DA:{n},{int((name, n) in hits)}", file=out)
            print(f"LF:{len(numbers)}", file=out)
            print(f"LH:{sum((name, n) in hits for n in numbers)}", file=out)
            print("end_of_record", file=out)


def summary(base, suites):
    if not (REST | {"main.rs", "app.rs"}).issubset({name for name, _ in base}):
        raise ValueError("Missing production server entry points or REST modules")
    rest = {line for line in base if line[0] in REST}
    rows = ["| Suite | Scope | Covered / executable | Coverage | Minimum | Result |",
            "|---|---|---:|---:|---:|---|"]
    passed = True
    for suite, thresholds in MINIMUM.items():
        for (scope, lines), minimum in zip([("Server", base), ("REST", rest)], thresholds):
            covered = len(lines & suites[suite])
            total = len(lines)
            ok = 100 * covered >= minimum * total
            passed &= ok
            rows.append(f"| {suite} | {scope} | {covered} / {total} | {100*covered/total:.2f}% "
                        f"| {minimum}% | {'Pass' if ok else 'Fail'} |")
    return "\n".join(rows) + "\n", passed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jobs", type=int, default=min(4, os.cpu_count() or 1),
                        help="Parallel corpus replay workers")
    parser.add_argument("--corpus", type=Path, help="Additional local corpus directory")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if args.corpus:
        args.corpus = args.corpus.resolve()
        if not args.corpus.is_dir():
            parser.error("--corpus must be a directory")
    os.chdir(ROOT)
    llvm = llvm_tools()
    OUTPUT.mkdir(parents=True, exist_ok=True)
    reports = OUTPUT / "reports"
    reports.mkdir(exist_ok=True)
    for name in ("summary.md", "regular.lcov", "fuzz.lcov"):
        (reports / name).unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(prefix="guardrail-web-coverage-") as work:
        tmp = Path(work)
        server = build(tmp, "web", "web", "--bin", "web")
        base = production_lines(llvm, server)
        tests = build(tmp, "web", "web", "--lib", "--no-run", test=True)
        regular = measure(llvm, tmp, "regular", tests,
                          lambda env: subprocess.run([tests], env=env, check=True))
        target = build(tmp, "guardrail-fuzz", "rest_authorization", "--bin", "rest_authorization",
                       "--features", "rest-authorization")
        fuzz = measure(llvm, tmp, "fuzz", target,
                       lambda env: replay(target, tmp, env, args.jobs, args.corpus))
        suites = {"regular": regular, "fuzz": fuzz}
        report, passed = summary(base, suites)
        for suite, hits in suites.items():
            write_lcov(reports / f"{suite}.lcov", base, hits)
        (reports / "summary.md").write_text(report)
        print(report, f"Reports in {reports}", sep="\n")
        return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
