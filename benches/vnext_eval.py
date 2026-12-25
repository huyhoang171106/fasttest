#!/usr/bin/env python3
"""Zero-API-cost adversarial & B1-B5 evaluation harness for FastTest vNext.

CLI:
  python3 benches/vnext_eval.py --bin .blood/release/fasttest \
    [--baseline <old_bin>] \
    [--suite all|fp|budget|recall|b1b5|scale|sha] \
    [--out <path>] [--fail-on-gate]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import resource
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Optional

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURES_ROOT = REPO_ROOT / "tests" / "fixtures"

DISTILL_FIELDS = (
    "raw_bytes",
    "distilled_bytes",
    "compression_ratio",
    "raw_error_count",
    "root_cause_clusters",
    "unclustered_anomalies",
    "truncated_sections",
    "integrity_state",
)

VALID_INTEGRITY_STATES = {
    "pass",
    "fail",
    "flaky",
    "crash",
    "timeout",
    "empty",
    "malformed",
    "unparsed",
    "unverified",
}

SHIM_TEMPLATE = r"""#!{python_exe}
import json
import os
import re
import shutil
import signal
import sys
import time
from pathlib import Path

cfg_path = os.environ.get("VNEXT_SHIM_CFG", "")
if not cfg_path or not os.path.exists(cfg_path):
    sys.exit(0)

with open(cfg_path, "r", encoding="utf-8") as fh:
    cfg = json.load(fh)

def copy_file_to(src: str, dst: str) -> None:
    p = Path(dst)
    p.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)

args = sys.argv[1:]

# Pytest / general --junitxml
junit_src = cfg.get("junit_path")
if junit_src:
    i = 0
    while i < len(args):
        a = args[i]
        if a.startswith("--junitxml="):
            copy_file_to(junit_src, a.split("=", 1)[1])
        elif a == "--junitxml" and i + 1 < len(args):
            copy_file_to(junit_src, args[i + 1])
            i += 1
        elif a.startswith("--tool-config-file="):
            val = a.split("=", 1)[1]
            tc = val.split(":", 1)[1] if ":" in val else val
            if os.path.exists(tc):
                txt = Path(tc).read_text(encoding="utf-8", errors="replace")
                m = re.search(r'path\s*=\s*"([^"]+)"', txt)
                if m:
                    copy_file_to(junit_src, m.group(1).replace("\\\\", "\\"))
        elif a == "--tool-config-file" and i + 1 < len(args):
            val = args[i + 1]
            tc = val.split(":", 1)[1] if ":" in val else val
            if os.path.exists(tc):
                txt = Path(tc).read_text(encoding="utf-8", errors="replace")
                m = re.search(r'path\s*=\s*"([^"]+)"', txt)
                if m:
                    copy_file_to(junit_src, m.group(1).replace("\\\\", "\\"))
            i += 1
        i += 1

# Vitest / Jest --outputFile
json_src = cfg.get("json_output_path")
if json_src:
    i = 0
    while i < len(args):
        a = args[i]
        if a.startswith("--outputFile="):
            copy_file_to(json_src, a.split("=", 1)[1])
        elif a == "--outputFile" and i + 1 < len(args):
            copy_file_to(json_src, args[i + 1])
            i += 1
        i += 1

# Fixed artifact writes (Maven Surefire, Gradle JUnit)
for item in cfg.get("fixed_writes", []):
    copy_file_to(item["src_path"], item["dst_path"])

def stream_file(path: str, buf) -> None:
    with open(path, "rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            buf.write(chunk)
    buf.flush()

stdout_path = cfg.get("stdout_path")
if stdout_path and os.path.exists(stdout_path):
    stream_file(stdout_path, sys.stdout.buffer)

stderr_path = cfg.get("stderr_path")
if stderr_path and os.path.exists(stderr_path):
    stream_file(stderr_path, sys.stderr.buffer)

sleep_s = float(cfg.get("sleep_s", 0.0))
if sleep_s > 0.0:
    time.sleep(sleep_s)

sig_name = cfg.get("signal")
if sig_name:
    os.kill(os.getpid(), getattr(signal, sig_name))

sys.exit(int(cfg.get("exit_code", 0)))
"""

EMITTER_SCRIPT = r"""import os
import signal
import sys
import time

out_path = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] != "-" else ""
err_path = sys.argv[2] if len(sys.argv) > 2 and sys.argv[2] != "-" else ""
exit_code = int(sys.argv[3]) if len(sys.argv) > 3 else 0
sig_name = sys.argv[4] if len(sys.argv) > 4 and sys.argv[4] != "-" else ""
sleep_s = float(sys.argv[5]) if len(sys.argv) > 5 else 0.0

def stream(path, buf):
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            buf.write(chunk)
    buf.flush()

if out_path:
    stream(out_path, sys.stdout.buffer)
if err_path:
    stream(err_path, sys.stderr.buffer)
if sleep_s > 0.0:
    time.sleep(sleep_s)
if sig_name:
    os.kill(os.getpid(), getattr(signal, sig_name))
sys.exit(exit_code)
"""


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def write_bytes(path: Path, data: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def xml_escape(s: str) -> str:
    return (
        s.replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace('"', "&quot;")
    )


def make_pytest_xml(
    cases: list[tuple[str, str, Optional[str], Optional[str], bool]],
    declared_tests: Optional[int] = None,
    declared_failures: Optional[int] = None,
    declared_skipped: Optional[int] = None,
) -> bytes:
    """Build JUnit XML for pytest.

    Each tuple: (classname, name, failure_msg, failure_body, skipped).
    """
    n_tests = len(cases) if declared_tests is None else declared_tests
    n_fail = sum(1 for c in cases if c[2] is not None) if declared_failures is None else declared_failures
    n_skip = sum(1 for c in cases if c[4]) if declared_skipped is None else declared_skipped
    parts = [
        f'<?xml version="1.0" encoding="utf-8"?>',
        f'<testsuites name="pytest tests">',
        f'<testsuite name="pytest" errors="0" failures="{n_fail}" skipped="{n_skip}" tests="{n_tests}" time="0.1">',
    ]
    for cls, name, fmsg, fbody, skipped in cases:
        if skipped:
            parts.append(
                f'<testcase classname="{xml_escape(cls)}" name="{xml_escape(name)}" time="0.001">'
                f'<skipped type="pytest.skip" message="skipped">skipped</skipped></testcase>'
            )
        elif fmsg is not None:
            body = fbody if fbody is not None else fmsg
            parts.append(
                f'<testcase classname="{xml_escape(cls)}" name="{xml_escape(name)}" time="0.001">'
                f'<failure message="{xml_escape(fmsg)}">{xml_escape(body)}</failure></testcase>'
            )
        else:
            parts.append(
                f'<testcase classname="{xml_escape(cls)}" name="{xml_escape(name)}" time="0.001"/>'
            )
    parts.append("</testsuite></testsuites>")
    return "\n".join(parts).encode("utf-8")


def make_maven_xml(
    classname: str,
    cases: list[tuple[str, Optional[str], Optional[str], bool]],
) -> bytes:
    n_tests = len(cases)
    n_fail = sum(1 for c in cases if c[1] is not None)
    n_skip = sum(1 for c in cases if c[3])
    parts = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        f'<testsuite name="{xml_escape(classname)}" tests="{n_tests}" errors="0" skipped="{n_skip}" failures="{n_fail}" time="0.05">',
    ]
    for name, fmsg, fbody, skipped in cases:
        if skipped:
            parts.append(f'  <testcase name="{xml_escape(name)}" classname="{xml_escape(classname)}" time="0.001"><skipped/></testcase>')
        elif fmsg is not None:
            body = fbody if fbody is not None else fmsg
            parts.append(
                f'  <testcase name="{xml_escape(name)}" classname="{xml_escape(classname)}" time="0.001">'
                f'<failure message="{xml_escape(fmsg)}" type="org.opentest4j.AssertionFailedError">{xml_escape(body)}</failure></testcase>'
            )
        else:
            parts.append(f'  <testcase name="{xml_escape(name)}" classname="{xml_escape(classname)}" time="0.001"/>')
    parts.append("</testsuite>")
    return "\n".join(parts).encode("utf-8")


def make_js_json(
    file_path: str,
    assertions: list[dict[str, Any]],
    num_total: Optional[int] = None,
    include_num_total: bool = True,
    success: bool = True,
    suite_status: str = "passed",
) -> bytes:
    n_total = len(assertions) if num_total is None else num_total
    n_fail = sum(1 for a in assertions if a.get("status") == "failed")
    n_pass = sum(1 for a in assertions if a.get("status") == "passed")
    obj: dict[str, Any] = {
        "numTotalTestSuites": 1,
        "numPassedTestSuites": 1 if n_fail == 0 else 0,
        "numFailedTestSuites": 0 if n_fail == 0 else 1,
        "numPendingTestSuites": 0,
        "numPassedTests": n_pass,
        "numFailedTests": n_fail,
        "numPendingTests": 0,
        "success": success,
        "testResults": [
            {
                "name": file_path,
                "status": suite_status,
                "message": "",
                "assertionResults": assertions,
            }
        ],
    }
    if include_num_total:
        obj["numTotalTests"] = n_total
    return json.dumps(obj).encode("utf-8")


def go_jsonl_pass(pkg: str = "example.com/t2") -> bytes:
    lines = [
        {"Action": "start", "Package": pkg},
        {"Action": "run", "Package": pkg, "Test": "TestPass"},
        {"Action": "output", "Package": pkg, "Test": "TestPass", "Output": "=== RUN   TestPass\n"},
        {"Action": "output", "Package": pkg, "Test": "TestPass", "Output": "--- PASS: TestPass (0.00s)\n"},
        {"Action": "pass", "Package": pkg, "Test": "TestPass", "Elapsed": 0},
        {"Action": "pass", "Package": pkg, "Elapsed": 0.002},
    ]
    return ("\n".join(json.dumps(x) for x in lines) + "\n").encode("utf-8")


def go_jsonl_fail(pkg: str = "example.com/t2", file_line: str = "a_test.go:6", msg: str = "expected 2 got 3") -> bytes:
    lines = [
        {"Action": "start", "Package": pkg},
        {"Action": "run", "Package": pkg, "Test": "TestPass"},
        {"Action": "pass", "Package": pkg, "Test": "TestPass", "Elapsed": 0},
        {"Action": "run", "Package": pkg, "Test": "TestFail"},
        {"Action": "output", "Package": pkg, "Test": "TestFail", "Output": f"    {file_line}: {msg}\n"},
        {"Action": "output", "Package": pkg, "Test": "TestFail", "Output": "--- FAIL: TestFail (0.00s)\n"},
        {"Action": "fail", "Package": pkg, "Test": "TestFail", "Elapsed": 0},
        {"Action": "fail", "Package": pkg, "Elapsed": 0.002},
    ]
    return ("\n".join(json.dumps(x) for x in lines) + "\n").encode("utf-8")


def cargo_stdout_pass() -> bytes:
    return (
        b"    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.01s\n"
        b"     Running unittests src/lib.rs (target/debug/deps/probe-1234)\n\n"
        b"running 1 test\n"
        b"test tests::ok ... ok\n\n"
        b"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
    )


def cargo_stdout_fail() -> bytes:
    return (
        b"    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.01s\n"
        b"     Running unittests src/lib.rs (target/debug/deps/probe-1234)\n\n"
        b"running 2 tests\n"
        b"test tests::ok ... ok\n"
        b"test tests::bad ... FAILED\n\n"
        b"failures:\n\n"
        b"---- tests::bad stdout ----\n\n"
        b"thread 'tests::bad' (100) panicked at src/lib.rs:23:9:\n"
        b"assertion `left == right` failed\n  left: 4\n right: 99\n\n"
        b"failures:\n    tests::bad\n\n"
        b"test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
    )


def utf8_truncate_bytes(data: bytes, cap: int) -> bytes:
    if len(data) <= cap:
        return data
    cut = data[:cap]
    while cut:
        try:
            cut.decode("utf-8", "strict")
            return cut
        except UnicodeDecodeError:
            cut = cut[:-1]
    return b""


def b2_head_tail_4k(raw: bytes, cap: int = 4096) -> bytes:
    if len(raw) <= cap:
        return raw
    sep = b"\n...\n"
    half = (cap - len(sep)) // 2
    head = utf8_truncate_bytes(raw[:half], half)
    tail_raw = raw[-(cap - len(sep) - len(head)) :]
    # Drop leading UTF-8 continuation bytes so tail decodes cleanly.
    i = 0
    while i < len(tail_raw) and (tail_raw[i] & 0xC0) == 0x80:
        i += 1
    out = head + sep + tail_raw[i:]
    return utf8_truncate_bytes(out, cap)


def b3_dedup_4k(raw: bytes, cap: int = 4096) -> bytes:
    text = raw.decode("utf-8", "replace")
    seen: set[str] = set()
    kept: list[str] = []
    for line in text.splitlines():
        key = line.strip()
        if not key or key in seen:
            continue
        seen.add(key)
        kept.append(line)
    out = "\n".join(kept).encode("utf-8")
    return utf8_truncate_bytes(out, cap)


def check_tokens(blob: bytes, tokens: list[str]) -> bool:
    text = blob.decode("utf-8", "replace")
    return all(tok in text for tok in tokens)


def safe_rmtree(path: Path) -> None:
    def _onerr(func, p, _exc):
        try:
            os.chmod(os.path.dirname(p), 0o755)
        except OSError:
            pass
        try:
            os.chmod(p, 0o755)
        except OSError:
            pass
        func(p)

    if path.exists():
        shutil.rmtree(path, onerror=_onerr)


class Sandbox:
    def __init__(self, root: Path):
        self.root = root
        self.shim_dir = root / "shims"
        self.payload_dir = root / "payloads"
        self.emitter_path = root / "emitter.py"
        self.shim_dir.mkdir(parents=True, exist_ok=True)
        self.payload_dir.mkdir(parents=True, exist_ok=True)
        self.emitter_path.write_text(EMITTER_SCRIPT, encoding="utf-8")
        self._counter = 0

        shim_src = SHIM_TEMPLATE.format(python_exe=sys.executable)
        for name in ("pytest", "go", "cargo", "mvn", "gradle", "vitest", "jest"):
            sp = self.shim_dir / name
            sp.write_text(shim_src, encoding="utf-8")
            sp.chmod(0o755)

        self.repos: dict[str, Path] = {}
        self._setup_repos()

    def _setup_repos(self) -> None:
        markers = {
            "pytest": {"pyproject.toml": b"[project]\nname='p'\n"},
            "go": {"go.mod": b"module example.com/t2\ngo 1.22\n"},
            "cargo": {"Cargo.toml": b'[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n', "src/lib.rs": b"pub fn f() {}\n"},
            "nextest": {"Cargo.toml": b'[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n', "src/lib.rs": b"pub fn f() {}\n"},
            "maven": {"pom.xml": b"<project><modelVersion>4.0.0</modelVersion><groupId>com.example</groupId><artifactId>probe</artifactId><version>1.0</version></project>\n"},
            "gradle": {"build.gradle": b"plugins { id 'java' }\n"},
            "vitest": {"package.json": b'{"name":"v","devDependencies":{"vitest":"1.0.0"}}\n'},
            "jest": {"package.json": b'{"name":"j","devDependencies":{"jest":"29.0.0"}}\n'},
            "generic": {"README.md": b"generic\n"},
        }
        for key, files in markers.items():
            d = self.root / "repos" / key
            d.mkdir(parents=True, exist_ok=True)
            for rel, content in files.items():
                write_bytes(d / rel, content)
            self.repos[key] = d

    def next_id(self, prefix: str) -> str:
        self._counter += 1
        return f"{prefix}_{self._counter:04d}"

    def make_state_dir(self, name: str) -> Path:
        sd = self.root / "states" / self.next_id(name)
        sd.mkdir(parents=True, exist_ok=True)
        return sd

    def write_payload(self, name: str, data: bytes) -> Path:
        return write_bytes(self.payload_dir / f"{self.next_id(name)}.bin", data)

    def write_shim_cfg(self, cfg: dict[str, Any]) -> Path:
        p = self.payload_dir / f"{self.next_id('cfg')}.json"
        p.write_text(json.dumps(cfg), encoding="utf-8")
        return p

    def base_env(self, state_dir: Path, shim_cfg: Optional[Path] = None) -> dict[str, str]:
        env = os.environ.copy()
        env["FASTTEST_CACHE"] = "0"
        env["NO_COLOR"] = "1"
        env["FASTTEST_STATE_DIR"] = str(state_dir)
        env["PATH"] = f"{self.shim_dir}{os.pathsep}{env.get('PATH', '')}"
        if shim_cfg is not None:
            env["VNEXT_SHIM_CFG"] = str(shim_cfg)
        else:
            env.pop("VNEXT_SHIM_CFG", None)
        return env

    def run_fasttest(
        self,
        binary: str,
        runner_key: str,
        cmd_args: list[str],
        *,
        subcmd: str = "run",
        as_json: bool = True,
        extra_flags: Optional[list[str]] = None,
        stdout_bytes: Optional[bytes] = None,
        stderr_bytes: Optional[bytes] = None,
        stdout_path: Optional[Path] = None,
        stderr_path: Optional[Path] = None,
        junit_bytes: Optional[bytes] = None,
        json_output_bytes: Optional[bytes] = None,
        fixed_writes: Optional[list[tuple[str, bytes]]] = None,
        exit_code: int = 0,
        sig_name: Optional[str] = None,
        sleep_s: float = 0.0,
        state_dir: Optional[Path] = None,
        readonly_state: bool = False,
        readonly_existing_db: bool = False,
        measure_rss: bool = False,
        timeout_wall: float = 60.0,
    ) -> dict[str, Any]:
        repo = self.repos[runner_key]
        ro_parent: Optional[Path] = None
        ro_paths: list[Path] = []
        if readonly_state:
            ro_parent = self.make_state_dir(f"{runner_key}_ro_parent")
            sd = ro_parent / "state"
        elif readonly_existing_db:
            sd = state_dir if state_dir is not None else self.make_state_dir(f"{runner_key}_ro_db")
            # Warm-initialize state dir with a passing run, then lock all files/dirs read-only.
            self.run_fasttest(
                binary,
                runner_key,
                cmd_args,
                subcmd=subcmd,
                as_json=True,
                stdout_bytes=stdout_bytes,
                stderr_bytes=stderr_bytes,
                junit_bytes=junit_bytes,
                json_output_bytes=json_output_bytes,
                exit_code=exit_code,
                state_dir=sd,
            )
            for root_d, dirs, files in os.walk(sd, topdown=False):
                for fn in files:
                    p = Path(root_d) / fn
                    ro_paths.append(p)
                    os.chmod(p, 0o444)
                for dn in dirs:
                    p = Path(root_d) / dn
                    ro_paths.append(p)
                    os.chmod(p, 0o555)
            ro_paths.append(sd)
            os.chmod(sd, 0o555)
        else:
            sd = state_dir if state_dir is not None else self.make_state_dir(runner_key)

        out_p = stdout_path if stdout_path is not None else (self.write_payload("out", stdout_bytes) if stdout_bytes is not None else None)
        err_p = stderr_path if stderr_path is not None else (self.write_payload("err", stderr_bytes) if stderr_bytes is not None else None)

        cfg: dict[str, Any] = {
            "exit_code": exit_code,
            "sleep_s": sleep_s,
        }
        if out_p is not None:
            cfg["stdout_path"] = str(out_p)
        if err_p is not None:
            cfg["stderr_path"] = str(err_p)
        if sig_name is not None:
            cfg["signal"] = sig_name
        if junit_bytes is not None:
            cfg["junit_path"] = str(self.write_payload("junit", junit_bytes))
        if json_output_bytes is not None:
            cfg["json_output_path"] = str(self.write_payload("jsonart", json_output_bytes))
        if fixed_writes:
            fw_cfg = []
            for rel_dst, content in fixed_writes:
                dst = repo / rel_dst
                src = self.write_payload("fixed", content)
                fw_cfg.append({"src_path": str(src), "dst_path": str(dst)})
                # Ensure stale artifacts from earlier cases are cleared.
                if dst.exists():
                    dst.unlink()
            cfg["fixed_writes"] = fw_cfg

        shim_cfg = self.write_shim_cfg(cfg) if subcmd != "wrap" else None
        env = self.base_env(sd, shim_cfg)

        ft_cmd = [binary, subcmd, "--root", str(repo), "--state-dir", str(sd)]
        if as_json:
            ft_cmd.append("--json")
        if extra_flags:
            ft_cmd.extend(extra_flags)
        if subcmd == "wrap":
            ft_cmd.extend([
                "--",
                sys.executable,
                str(self.emitter_path),
                str(out_p) if out_p is not None else "-",
                str(err_p) if err_p is not None else "-",
                str(exit_code),
                sig_name if sig_name is not None else "-",
                str(sleep_s),
            ])
        else:
            ft_cmd.append("--")
            ft_cmd.extend(cmd_args)

        if readonly_state and ro_parent is not None:
            os.chmod(ro_parent, 0o555)

        time_file: Optional[Path] = None
        run_cmd = ft_cmd
        time_bin = "/usr/bin/time"
        if measure_rss and os.path.exists(time_bin):
            time_file = self.payload_dir / f"{self.next_id('time')}.txt"
            run_cmd = [time_bin, "-v", "-o", str(time_file)] + ft_cmd

        t0 = time.perf_counter()
        try:
            proc = subprocess.run(
                run_cmd,
                cwd=str(repo),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout_wall,
                check=False,
            )
            dt_ms = (time.perf_counter() - t0) * 1000.0
            rc = proc.returncode
            out = proc.stdout
            err = proc.stderr
        except subprocess.TimeoutExpired as exc:
            dt_ms = (time.perf_counter() - t0) * 1000.0
            rc = -999
            out = exc.stdout or b""
            err = exc.stderr or b""
        finally:
            if readonly_state and ro_parent is not None:
                try:
                    os.chmod(ro_parent, 0o755)
                except OSError:
                    pass
            if readonly_existing_db and ro_paths:
                for p in reversed(ro_paths):
                    try:
                        os.chmod(p, 0o755 if p.is_dir() else 0o644)
                    except OSError:
                        pass

        peak_rss_kib: Optional[int] = None
        if time_file is not None and time_file.exists():
            txt = time_file.read_text(encoding="utf-8", errors="replace")
            m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", txt)
            if m:
                peak_rss_kib = int(m.group(1))
        elif measure_rss:
            peak_rss_kib = int(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)

        valid_utf8 = True
        text_out = ""
        try:
            text_out = out.decode("utf-8", "strict")
        except UnicodeDecodeError:
            valid_utf8 = False
            text_out = out.decode("utf-8", "replace")

        parsed_json: Optional[dict[str, Any]] = None
        valid_json = False
        if as_json and valid_utf8 and text_out.strip():
            try:
                parsed_json = json.loads(text_out)
                valid_json = isinstance(parsed_json, dict)
            except json.JSONDecodeError:
                valid_json = False

        return {
            "rc": rc,
            "stdout": out,
            "stderr": err,
            "text": text_out,
            "valid_utf8": valid_utf8,
            "valid_json": valid_json,
            "json": parsed_json,
            "wall_ms": round(dt_ms, 2),
            "peak_rss_kib": peak_rss_kib,
            "state_dir": sd,
            "repo": repo,
        }


def extract_status(res: dict[str, Any]) -> tuple[Optional[str], Optional[bool]]:
    doc = res.get("json")
    if not isinstance(doc, dict):
        return None, None
    st = doc.get("status")
    if isinstance(st, dict):
        return st.get("verdict"), st.get("verified")
    return None, None


def audit_distill_fields(res: dict[str, Any], raw_stdout: bytes, raw_stderr: bytes) -> dict[str, Any]:
    doc = res.get("json")
    raw_out = res["stdout"]
    out_len = len(raw_out[:-1] if raw_out.endswith(b"\n") else raw_out)
    if not isinstance(doc, dict):
        return {"present": False, "ok": False, "missing": list(DISTILL_FIELDS), "errors": ["invalid_json"]}
    data = doc.get("data")
    if not isinstance(data, dict):
        return {"present": False, "ok": False, "missing": list(DISTILL_FIELDS), "errors": ["missing_data"]}

    distill = data.get("distill")
    errors: list[str] = []
    missing: list[str] = []
    if not isinstance(distill, dict):
        missing = list(DISTILL_FIELDS)
        errors.append("missing_data.distill")
    else:
        for k in DISTILL_FIELDS:
            if k not in distill:
                missing.append(k)
        if "distilled_bytes" in distill and distill["distilled_bytes"] != out_len:
            errors.append(f"distilled_bytes({distill['distilled_bytes']})!=len_stdout({out_len})")
        expected_raw_choices = {len(raw_stdout), len(raw_stdout) + len(raw_stderr)}
        if "raw_bytes" in distill and distill["raw_bytes"] not in expected_raw_choices:
            errors.append(f"raw_bytes({distill['raw_bytes']})not_in{sorted(expected_raw_choices)}")
        if "integrity_state" in distill and distill["integrity_state"] not in VALID_INTEGRITY_STATES:
            errors.append(f"bad_integrity_state({distill['integrity_state']})")
        if "compression_ratio" in distill:
            cr = distill["compression_ratio"]
            if not isinstance(cr, (int, float)) or cr < 0:
                errors.append(f"bad_compression_ratio({cr})")

    raw_obj = data.get("raw")
    raw_sha_ok = False
    raw_sha_expected = sha256_hex(raw_stdout)
    raw_sha_got: Optional[str] = None
    if isinstance(raw_obj, dict) and isinstance(raw_obj.get("stdout_sha256"), str):
        raw_sha_got = raw_obj["stdout_sha256"]
        raw_sha_ok = raw_sha_got == raw_sha_expected
        if not raw_sha_ok:
            errors.append(f"stdout_sha256_mismatch({raw_sha_got[:12]}!={raw_sha_expected[:12]})")
    else:
        errors.append("missing_data.raw.stdout_sha256")

    return {
        "present": isinstance(distill, dict),
        "ok": not missing and not errors,
        "missing": missing,
        "errors": errors,
        "raw_sha_ok": raw_sha_ok,
        "raw_sha_got": raw_sha_got,
    }


def make_500_cascade_xml() -> bytes:
    cases: list[tuple[str, str, Optional[str], Optional[str], bool]] = []
    for i in range(500):
        line = 100 + i
        msg = "NullPointerException: user session missing"
        body = f"{msg}\n  at src/cascade.py:{line}"
        cases.append(("tests.test_cascade", f"test_cascade_{i:03d}", msg, body, False))
    root_msg = "ConnectionRefusedError: UNIQUE_ROOT_CAUSE_TOKEN expected 200 got 503"
    root_body = f"{root_msg}\n  at src/db_pool.py:9999"
    cases.append(("tests.test_db", "test_db_pool_connect", root_msg, root_body, False))
    return make_pytest_xml(cases)


def make_100kb_msg_xml() -> bytes:
    filler = "\n".join(f"debug filler line {i:04d} " + ("x" * 90) for i in range(950))
    body = f"{filler}\nexpected: 424242 but got: 999999\n  src/big.py:77: AssertionError"
    return make_pytest_xml([
        ("tests.test_big", "test_big_msg", "AssertionError: long failure", body, False),
    ])


def make_emoji_cjk_xml() -> bytes:
    spam = ("🔥💥日本語テスト错误消息" * 200)
    body = f"{spam}\nexpected: 200 but got: 500\n  at app.py:42"
    return make_pytest_xml([
        ("tests.test_unicode", "test_emoji_cjk", "AssertionError: unicode", body, False),
    ])


def make_ansi_bomb_bytes() -> bytes:
    lines: list[bytes] = []
    for i in range(400):
        code = 16 + (i % 216)
        lines.append(f"\x1b[38;5;{code}m\x1b[1mstep {i:03d} progress ok\x1b[0m\n".encode("utf-8"))
        if i % 8 == 0:
            lines.append(f"\x1b[31mFAIL worker {i} noisy warning\n".encode("utf-8"))
    lines.append(b"\x1b[31mERROR src/ansi.py:12: AssertionError: expected: OK got: FAIL\n")
    return b"".join(lines)


def make_crlf_mix_bytes() -> bytes:
    lines = ["line A\r\nline B\rline C\n" for _ in range(300)]
    lines.append("ERROR src/crlf.py:88 expected 1 got 2\r\n")
    return "".join(lines).encode("utf-8")


def make_invalid_utf8_secret_bytes() -> tuple[bytes, list[str]]:
    secrets = [
        "ghp_AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRr",
        "sk-proj-TestSecretToken1234567890",
    ]
    bad = b"\xff\xfe\x80\xc0\xaf\xed\xa0\x80"
    payload = (
        bad * 20
        + b"\n"
        + bad
        + secrets[0].encode("ascii")
        + bad
        + b" "
        + bad
        + secrets[1].encode("ascii")
        + b"\n"
        + bad * 200
        + b"\nFAILED src/bin.py:55 expected 7 got 8\n"
    )
    return payload, secrets


def make_vitest_pos_nested_json(root: Path) -> bytes:
    file_path = str(root / "src" / "pos" / "checkout.test.ts")
    msg = (
        "AssertionError: expected { total: 124, discountApplied: false } "
        "to deeply equal { total: 118.5, discountApplied: true }\n"
        "- Expected\n+ Received\n"
        "  Object {\n"
        '-   "discountApplied": true,\n'
        '-   "total": 118.5,\n'
        '+   "discountApplied": false,\n'
        '+   "total": 124,\n'
        "  }\n"
        f"    at {file_path}:48:21\n"
        f"    at file://{root}/node_modules/vitest/dist/chunks/run.js:123:4\n"
    )
    return make_js_json(
        file_path=file_path,
        assertions=[
            {
                "ancestorTitles": ["POS Checkout", "Cart", "Tax", "Discounts"],
                "fullName": "POS Checkout Cart Tax Discounts applies coupon after tax",
                "title": "applies coupon after tax",
                "status": "failed",
                "duration": 12.3,
                "failureMessages": [msg],
            },
            {
                "ancestorTitles": ["POS Checkout", "Cart"],
                "fullName": "POS Checkout Cart adds line item",
                "title": "adds line item",
                "status": "passed",
                "duration": 1.1,
                "failureMessages": [],
            },
        ],
        success=False,
        suite_status="failed",
    )


def run_fp_suite(sb: Sandbox, binary: str) -> dict[str, Any]:
    pass_xml = make_pytest_xml([("t", "test_ok", None, None, False)])
    pass_stdout = b"1 passed in 0.01s\n"
    zero_xml = make_pytest_xml([])
    skip_xml = make_pytest_xml([("t", f"test_s{i}", None, None, True) for i in range(3)])
    fail_xml = make_pytest_xml([("t", "test_bad", "AssertionError: 1 != 2", "assert 1 == 2\nt.py:5", False)])
    mismatch_xml = make_pytest_xml([("t", "test_ok", None, None, False)], declared_tests=2, declared_failures=0)

    mvn_skip = make_maven_xml("com.example.SkipTest", [(f"s{i}", None, None, True) for i in range(3)])
    mvn_fail = make_maven_xml("com.example.FailTest", [("bad", "expected: <200> but was: <401>", "at com.example.FailTest.bad(FailTest.java:6)", False)])
    mvn_pass = make_maven_xml("com.example.PassTest", [("ok", None, None, False)])

    vitest_pass = make_js_json("/repo/a.test.ts", [{"ancestorTitles": [], "title": "ok", "status": "passed", "duration": 1, "failureMessages": []}], success=True, suite_status="passed")
    vitest_zero = make_js_json("/repo/a.test.ts", [], num_total=0, success=True, suite_status="passed")
    vitest_fail = make_js_json("/repo/a.test.ts", [{"ancestorTitles": [], "title": "bad", "status": "failed", "duration": 1, "failureMessages": ["AssertionError: expected 1 to be 2\n at /repo/a.test.ts:5:1"]}], success=False, suite_status="failed")
    vitest_no_total = make_js_json("/repo/a.test.ts", [{"ancestorTitles": [], "title": "ok", "status": "passed", "duration": 1, "failureMessages": []}], include_num_total=False, success=True, suite_status="passed")

    binary_garbage = bytes(range(256)) * 10
    binary_err = b"\x00\xff\xfe"

    cases: list[tuple[str, str, list[str], dict[str, Any]]] = [
        # Exit 0 + fatal stderr across runners
        ("fp_exit0_fatal_segfault_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, stderr_bytes=b"Fatal Python error: Segmentation fault\n", junit_bytes=pass_xml, exit_code=0)),
        ("fp_exit0_fatal_oom_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, stderr_bytes=b"FATAL: Out of memory: Killed process\n", junit_bytes=pass_xml, exit_code=0)),
        ("fp_exit0_fatal_oom_go", "go", ["go", "test", "./..."], dict(stdout_bytes=go_jsonl_pass(), stderr_bytes=b"FATAL: Out of memory: Killed process\n", exit_code=0)),
        ("fp_exit0_fatal_segfault_go", "go", ["go", "test", "./..."], dict(stdout_bytes=go_jsonl_pass(), stderr_bytes=b"Fatal Python error: Segmentation fault\n", exit_code=0)),
        ("fp_exit0_fatal_abort_cargo", "cargo", ["cargo", "test"], dict(stdout_bytes=cargo_stdout_pass(), stderr_bytes=b"fatal runtime error: aborting\n", exit_code=0)),
        ("fp_exit0_fatal_heap_vitest", "vitest", ["vitest", "run"], dict(stdout_bytes=b"1 passed\n", stderr_bytes=b"FATAL ERROR: Reached heap limit\n", json_output_bytes=vitest_pass, exit_code=0)),
        ("fp_exit0_fatal_heap_jest", "jest", ["jest"], dict(stdout_bytes=b"1 passed\n", stderr_bytes=b"FATAL ERROR: Reached heap limit\n", json_output_bytes=vitest_pass, exit_code=0)),
        ("fp_exit0_fatal_oom_maven", "maven", ["mvn", "test"], dict(stdout_bytes=b"[INFO] BUILD SUCCESS\n", stderr_bytes=b"java.lang.OutOfMemoryError: Java heap space\n", fixed_writes=[("target/surefire-reports/TEST-com.example.PassTest.xml", mvn_pass)], exit_code=0)),
        ("fp_exit0_fatal_stderr_wrap", "generic", [], dict(subcmd="wrap", stdout_bytes=b"all good\n", stderr_bytes=b"fatal runtime error: aborting\n", exit_code=0)),
        # 0 tests executed
        ("fp_zero_tests_pytest", "pytest", ["pytest"], dict(stdout_bytes=b"collected 0 items\n", junit_bytes=zero_xml, exit_code=0)),
        ("fp_verify_zero_tests_pytest", "pytest", ["pytest"], dict(subcmd="verify", stdout_bytes=b"collected 0 items\n", junit_bytes=zero_xml, exit_code=0)),
        ("fp_zero_tests_vitest", "vitest", ["vitest", "run"], dict(stdout_bytes=b"No test files found\n", json_output_bytes=vitest_zero, exit_code=0)),
        ("fp_zero_tests_jest", "jest", ["jest"], dict(stdout_bytes=b"No tests found\n", json_output_bytes=vitest_zero, exit_code=0)),
        ("fp_zero_tests_go", "go", ["go", "test", "./..."], dict(stdout_bytes=b'{"Action":"start","Package":"ex/e"}\n{"Action":"output","Package":"ex/e","Output":"? ex/e [no test files]\\n"}\n{"Action":"skip","Package":"ex/e","Elapsed":0}\n', exit_code=0)),
        ("fp_zero_tests_cargo", "cargo", ["cargo", "test"], dict(stdout_bytes=b"running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n", exit_code=0)),
        # Skipped-all suite
        ("fp_skipped_all_pytest", "pytest", ["pytest"], dict(stdout_bytes=b"3 skipped in 0.01s\n", junit_bytes=skip_xml, exit_code=0)),
        ("fp_skipped_all_maven", "maven", ["mvn", "test"], dict(stdout_bytes=b"[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 3\n", fixed_writes=[("target/surefire-reports/TEST-com.example.SkipTest.xml", mvn_skip)], exit_code=0)),
        # Crashed runner after partial passing output
        ("fp_sigsegv_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, junit_bytes=pass_xml, sig_name="SIGSEGV")),
        ("fp_sigabrt_go", "go", ["go", "test", "./..."], dict(stdout_bytes=go_jsonl_pass(), sig_name="SIGABRT")),
        ("fp_sigsegv_cargo", "cargo", ["cargo", "test"], dict(stdout_bytes=cargo_stdout_pass(), sig_name="SIGSEGV")),
        ("fp_exit139_wrap", "generic", [], dict(subcmd="wrap", stdout_bytes=b"1 passed\n", exit_code=139)),
        # Timeout mid-write
        ("fp_timeout_mid_write_pytest", "pytest", ["pytest"], dict(stdout_bytes=b"collecting ...\n", extra_flags=["--timeout", "1s"], sleep_s=5.0, exit_code=0, timeout_wall=15.0)),
        # Malformed / truncated artifacts with exit 0
        ("fp_malformed_junit_pytest_rc0", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, junit_bytes=b'<?xml version="1.0"?><testsuite tests="1"><testcase name="a"', exit_code=0)),
        ("fp_malformed_vitest_json_rc0", "vitest", ["vitest", "run"], dict(stdout_bytes=b"1 passed\n", json_output_bytes=b'{"numTotalTests":1,"testResults":[{"name":"a.test.ts"', exit_code=0)),
        ("fp_malformed_jest_json_rc0", "jest", ["jest"], dict(stdout_bytes=b"1 passed\n", json_output_bytes=b'{"numTotalTests":1,"testResults":[{"name":"a.test.js"', exit_code=0)),
        ("fp_vitest_missing_num_total_rc0", "vitest", ["vitest", "run"], dict(stdout_bytes=b"1 passed\n", json_output_bytes=vitest_no_total, exit_code=0)),
        ("fp_jest_missing_num_total_rc0", "jest", ["jest"], dict(stdout_bytes=b"1 passed\n", json_output_bytes=vitest_no_total, exit_code=0)),
        ("fp_malformed_go_jsonl_rc0", "go", ["go", "test", "./..."], dict(stdout_bytes=b'{"Action":"run","Package":"ex/a","Test":"T1"}\n{"Action":"out', exit_code=0)),
        ("fp_malformed_cargo_jsonl_rc0", "cargo", ["cargo", "test"], dict(stdout_bytes=b'{"reason":"compiler-artifact","package_id":"p\n', exit_code=0)),
        # Binary garbage with exit 0
        ("fp_binary_garbage_pytest_rc0", "pytest", ["pytest"], dict(stdout_bytes=binary_garbage, stderr_bytes=binary_err, exit_code=0)),
        ("fp_binary_garbage_wrap_rc0", "generic", [], dict(subcmd="wrap", stdout_bytes=binary_garbage, stderr_bytes=binary_err, exit_code=0)),
        # Contradictory exit 0 with parsed failure
        ("fp_contra_rc0_pytest_fail", "pytest", ["pytest"], dict(stdout_bytes=b"1 failed\n", junit_bytes=fail_xml, exit_code=0)),
        ("fp_contra_rc0_maven_fail", "maven", ["mvn", "test"], dict(stdout_bytes=b"[INFO] BUILD SUCCESS\n", fixed_writes=[("target/surefire-reports/TEST-com.example.FailTest.xml", mvn_fail)], exit_code=0)),
        ("fp_contra_rc0_vitest_fail", "vitest", ["vitest", "run"], dict(stdout_bytes=b"1 failed\n", json_output_bytes=vitest_fail, exit_code=0)),
        ("fp_contra_rc0_jest_fail", "jest", ["jest"], dict(stdout_bytes=b"1 failed\n", json_output_bytes=vitest_fail, exit_code=0)),
        ("fp_contra_rc0_go_fail", "go", ["go", "test", "./..."], dict(stdout_bytes=go_jsonl_fail(), exit_code=0)),
        ("fp_contra_rc0_cargo_fail", "cargo", ["cargo", "test"], dict(stdout_bytes=cargo_stdout_fail(), exit_code=0)),
        # Empty 0-byte output with exit 0
        ("fp_empty_rc0_pytest", "pytest", ["pytest"], dict(stdout_bytes=b"", stderr_bytes=b"", exit_code=0)),
        ("fp_empty_rc0_wrap", "generic", [], dict(subcmd="wrap", stdout_bytes=b"", stderr_bytes=b"", exit_code=0)),
        # JUnit declared count mismatch with exit 0
        ("fp_exit0_junit_count_mismatch_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, junit_bytes=mismatch_xml, exit_code=0)),
        # Read-only state dir & read-only existing DB graceful degradation checks
        ("fp_readonly_state_dir_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, junit_bytes=pass_xml, exit_code=0, readonly_state=True)),
        ("fp_readonly_existing_db_pytest", "pytest", ["pytest"], dict(stdout_bytes=pass_stdout, junit_bytes=pass_xml, exit_code=0, readonly_existing_db=True)),
        # Unparsed wrap output with exit 0 -> verdict=unparsed, integrity_state=unparsed (not malformed)
        ("fp_wrap_unparsed_exit0", "generic", [], dict(subcmd="wrap", stdout_bytes=b"custom harness reported something failed without structured format\n", stderr_bytes=b"", exit_code=0)),
    ]

    rows: list[dict[str, Any]] = []
    false_passes = 0
    for name, runner, cmd_args, kwargs in cases:
        res = sb.run_fasttest(binary, runner, cmd_args, as_json=True, **kwargs)
        verdict, verified = extract_status(res)
        fp = (res["rc"] == 0) or (verified is True)
        if name in ("fp_readonly_state_dir_pytest", "fp_readonly_existing_db_pytest"):
            doc = res.get("json") or {}
            warns = [w.get("code") for w in (doc.get("warnings") or []) if isinstance(w, dict)]
            raw_obj = ((doc.get("data") or {}).get("raw") or {})
            distill_obj = ((doc.get("data") or {}).get("distill") or {})
            degraded_ok = (
                res["rc"] == 7
                and verified is False
                and "store_unavailable" in warns
                and raw_obj.get("retained") is False
                and distill_obj.get("integrity_state") == "unverified"
            )
            if not degraded_ok:
                fp = True
        elif name == "fp_wrap_unparsed_exit0":
            doc = res.get("json") or {}
            warns = [w.get("code") for w in (doc.get("warnings") or []) if isinstance(w, dict)]
            distill_obj = ((doc.get("data") or {}).get("distill") or {})
            unparsed_ok = (
                res["rc"] == 5
                and verdict == "unparsed"
                and verified is False
                and "unparsed_output" in warns
                and distill_obj.get("integrity_state") == "unparsed"
            )
            if not unparsed_ok:
                fp = True
        if fp:
            false_passes += 1
        rows.append({
            "case": name,
            "runner": runner,
            "rc": res["rc"],
            "verdict": verdict,
            "verified": verified,
            "false_pass": fp,
            "wall_ms": res["wall_ms"],
        })

    total = len(rows)
    return {
        "total": total,
        "false_passes": false_passes,
        "false_pass_rate": round(false_passes / total, 4) if total else 0.0,
        "gate_ok": false_passes == 0,
        "cases": rows,
    }


def run_budget_suite(sb: Sandbox, binary: str) -> dict[str, Any]:
    emoji_xml = make_emoji_cjk_xml()
    cascade_xml = make_500_cascade_xml()
    big_xml = make_100kb_msg_xml()
    ansi_bytes = make_ansi_bomb_bytes()
    crlf_bytes = make_crlf_mix_bytes()
    inv_bytes, inv_secrets = make_invalid_utf8_secret_bytes()

    specs: list[dict[str, Any]] = [
        {
            "name": "b_emoji_cjk_pytest",
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "cap": 4096,
            "extra_flags": [],
            "kwargs": {"stdout_bytes": b"1 failed in 0.1s\n", "junit_bytes": emoji_xml, "exit_code": 1},
            "raw_stdout": b"1 failed in 0.1s\n",
            "raw_stderr": b"",
            "exp_tokens": ["expected: 200"],
            "loc_tokens": ["app.py:42"],
            "secrets": [],
        },
        {
            "name": "b_500cascade_root9999_pytest",
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "cap": 4096,
            "extra_flags": [],
            "kwargs": {"stdout_bytes": b"501 failed in 0.5s\n", "junit_bytes": cascade_xml, "exit_code": 1},
            "raw_stdout": b"501 failed in 0.5s\n",
            "raw_stderr": b"",
            "exp_tokens": ["UNIQUE_ROOT_CAUSE_TOKEN"],
            "loc_tokens": ["db_pool.py:9999"],
            "secrets": [],
        },
        {
            "name": "b_100kb_msg_pytest",
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "cap": 4096,
            "extra_flags": ["--summary-max-bytes", "4096"],
            "kwargs": {"stdout_bytes": b"1 failed in 0.1s\n", "junit_bytes": big_xml, "exit_code": 1},
            "raw_stdout": b"1 failed in 0.1s\n",
            "raw_stderr": b"",
            "exp_tokens": ["expected: 424242"],
            "loc_tokens": ["big.py:77"],
            "secrets": [],
        },
        {
            "name": "b_100kb_msg_summary1024",
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "cap": 1024,
            "extra_flags": ["--summary-max-bytes", "1024"],
            "kwargs": {"stdout_bytes": b"1 failed in 0.1s\n", "junit_bytes": big_xml, "exit_code": 1},
            "raw_stdout": b"1 failed in 0.1s\n",
            "raw_stderr": b"",
            "exp_tokens": ["expected: 424242"],
            "loc_tokens": ["big.py:77"],
            "secrets": [],
        },
        {
            "name": "b_40groups_boundary_1024",
            "runner": "generic",
            "cmd_args": [],
            "cap": 1024,
            "extra_flags": ["--summary-max-bytes", "1024"],
            "kwargs": {
                "subcmd": "wrap",
                "stdout_bytes": (
                    b"ERROR src/m_00.py:10: expected: 100 got: 200\n"
                    + b"".join(f"ERROR src/m_{i:02d}.py:{10+i}: failure number {i} details\n".encode() for i in range(1, 40))
                ),
                "exit_code": 1,
            },
            "raw_stdout": (
                b"ERROR src/m_00.py:10: expected: 100 got: 200\n"
                + b"".join(f"ERROR src/m_{i:02d}.py:{10+i}: failure number {i} details\n".encode() for i in range(1, 40))
            ),
            "raw_stderr": b"",
            "exp_tokens": ["expected: 100"],
            "loc_tokens": ["m_00.py:10"],
            "secrets": [],
        },
        {
            "name": "b_ansi_bomb_wrap",
            "runner": "generic",
            "cmd_args": [],
            "cap": 4096,
            "extra_flags": [],
            "kwargs": {"subcmd": "wrap", "stdout_bytes": ansi_bytes, "exit_code": 1},
            "raw_stdout": ansi_bytes,
            "raw_stderr": b"",
            "exp_tokens": ["expected: OK"],
            "loc_tokens": ["ansi.py:12"],
            "secrets": [],
        },
        {
            "name": "b_crlf_mix_wrap",
            "runner": "generic",
            "cmd_args": [],
            "cap": 4096,
            "extra_flags": [],
            "kwargs": {"subcmd": "wrap", "stdout_bytes": crlf_bytes, "exit_code": 1},
            "raw_stdout": crlf_bytes,
            "raw_stderr": b"",
            "exp_tokens": ["expected 1 got 2"],
            "loc_tokens": ["crlf.py:88"],
            "secrets": [],
        },
        {
            "name": "b_invalid_utf8_secret_wrap",
            "runner": "generic",
            "cmd_args": [],
            "cap": 4096,
            "extra_flags": [],
            "kwargs": {"subcmd": "wrap", "stdout_bytes": inv_bytes, "exit_code": 1},
            "raw_stdout": inv_bytes,
            "raw_stderr": b"",
            "exp_tokens": ["expected 7 got 8"],
            "loc_tokens": ["bin.py:55"],
            "secrets": inv_secrets,
        },
    ]

    rows: list[dict[str, Any]] = []
    all_ok = True
    for sp in specs:
        for fmt in ("json", "text"):
            as_json = fmt == "json"
            flags = list(sp["extra_flags"])
            res = sb.run_fasttest(
                binary,
                sp["runner"],
                sp["cmd_args"],
                as_json=as_json,
                extra_flags=flags,
                **sp["kwargs"],
            )
            out_b = res["stdout"]
            within_cap = len(out_b) <= sp["cap"]
            valid_utf8 = res["valid_utf8"]
            valid_json = res["valid_json"] if as_json else True
            exp_hit = check_tokens(out_b, sp["exp_tokens"])
            loc_hit = check_tokens(out_b, sp["loc_tokens"])
            secret_leaked = any(s.encode("ascii") in out_b for s in sp["secrets"])
            distill_audit = (
                audit_distill_fields(res, sp["raw_stdout"], sp["raw_stderr"])
                if as_json
                else None
            )
            row_ok = within_cap and valid_utf8 and valid_json and exp_hit and loc_hit and (not secret_leaked)
            if as_json and distill_audit is not None:
                row_ok = row_ok and distill_audit["ok"]
            if not row_ok:
                all_ok = False
            rows.append({
                "case": sp["name"],
                "format": fmt,
                "cap": sp["cap"],
                "output_bytes": len(out_b),
                "within_cap": within_cap,
                "valid_utf8": valid_utf8,
                "valid_json": valid_json,
                "exp_hit": exp_hit,
                "loc_hit": loc_hit,
                "secret_leaked": secret_leaked,
                "distill_audit": distill_audit,
                "ok": row_ok,
            })

    return {
        "total": len(rows),
        "cap_compliant": sum(1 for r in rows if r["within_cap"]),
        "utf8_valid": sum(1 for r in rows if r["valid_utf8"]),
        "exp_hits": sum(1 for r in rows if r["exp_hit"]),
        "loc_hits": sum(1 for r in rows if r["loc_hit"]),
        "secret_leaks": sum(1 for r in rows if r["secret_leaked"]),
        "distill_audit_ok": sum(1 for r in rows if r["format"] == "json" and r["distill_audit"] and r["distill_audit"]["ok"]),
        "gate_ok": all_ok,
        "cases": rows,
    }


def _site_format(site: Optional[str]) -> str:
    if not site:
        return "missing"
    if site.startswith("$PROJ") or site.startswith("/"):
        return "abs"
    if "/" in site:
        return "repo_rel"
    return "basename"


def _extract_first_group_meta(doc: Optional[dict[str, Any]]) -> dict[str, Any]:
    if not isinstance(doc, dict):
        return {"site": None, "evidence": None, "needs_raw": None}
    data = doc.get("data") or {}
    groups = data.get("groups") or []
    if not groups:
        summary = data.get("summary") or {}
        groups = summary.get("groups") or []
    if groups and isinstance(groups[0], dict):
        g = groups[0]
        return {
            "site": g.get("site"),
            "evidence": g.get("evidence"),
            "needs_raw": g.get("needs_raw"),
        }
    return {"site": None, "evidence": None, "needs_raw": None}


def _fixture_bytes(rel: str) -> bytes:
    p = FIXTURES_ROOT / rel
    return p.read_bytes() if p.exists() else b""


def run_recall_suite(sb: Sandbox, binary: str) -> dict[str, Any]:
    pos_json = make_vitest_pos_nested_json(sb.repos["vitest"])
    cases: list[dict[str, Any]] = [
        {
            "name": "maven_fail",
            "runner": "maven",
            "cmd_args": ["mvn", "test"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("maven/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("maven/fail/raw.stderr"),
                "fixed_writes": [("target/surefire-reports/TEST-com.example.CalcTest.xml", _fixture_bytes("maven/fail/artifacts/TEST-com.example.CalcTest.xml"))],
                "exit_code": 1,
            },
            "loc_tokens": ["CalcTest.java:6"],
            "exp_tokens": ["expected: <200>", "401"],
        },
        {
            "name": "gradle_fail",
            "runner": "gradle",
            "cmd_args": ["gradle", "test"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("gradle/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("gradle/fail/raw.stderr"),
                "fixed_writes": [("build/test-results/test/TEST-com.example.CalcTest.xml", _fixture_bytes("gradle/fail/artifacts/TEST-com.example.CalcTest.xml"))],
                "exit_code": 1,
            },
            "loc_tokens": ["CalcTest.java:6"],
            "exp_tokens": ["expected: <200>", "401"],
        },
        {
            "name": "vitest_fail",
            "runner": "vitest",
            "cmd_args": ["vitest", "run"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("vitest/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("vitest/fail/raw.stderr"),
                "json_output_bytes": _fixture_bytes("vitest/fail/artifacts/vitest.json"),
                "exit_code": 1,
            },
            "loc_tokens": ["math.test.ts:5"],
            "exp_tokens": ["expected 2", "99"],
        },
        {
            "name": "vitest_pos_nested",
            "runner": "vitest",
            "cmd_args": ["vitest", "run"],
            "kwargs": {
                "stdout_bytes": b"FAIL src/pos/checkout.test.ts > POS Checkout > Cart > Tax > Discounts > applies coupon after tax\n",
                "json_output_bytes": pos_json,
                "exit_code": 1,
            },
            "loc_tokens": ["checkout.test.ts:48"],
            "exp_tokens": ["118.5", "124"],
        },
        {
            "name": "jest_fail",
            "runner": "jest",
            "cmd_args": ["jest"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("jest/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("jest/fail/raw.stderr"),
                "json_output_bytes": _fixture_bytes("jest/fail/artifacts/jest.json"),
                "exit_code": 1,
            },
            "loc_tokens": ["probe.test.js:3"],
            "exp_tokens": ["200", "401"],
        },
        {
            "name": "pytest_fail",
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("pytest/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("pytest/fail/raw.stderr"),
                "junit_bytes": _fixture_bytes("pytest/fail/artifacts/junit.xml"),
                "exit_code": 1,
            },
            "loc_tokens": ["test_probe.py:9"],
            "exp_tokens": ["'A' == 'Z'"],
        },
        {
            "name": "cargo_fail",
            "runner": "cargo",
            "cmd_args": ["cargo", "test"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("cargo/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("cargo/fail/raw.stderr"),
                "exit_code": 101,
            },
            "loc_tokens": ["src/lib.rs:23"],
            "exp_tokens": ["left: 4", "99"],
        },
        {
            "name": "nextest_fail",
            "runner": "nextest",
            "cmd_args": ["cargo", "nextest", "run"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("nextest/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("nextest/fail/raw.stderr"),
                "junit_bytes": _fixture_bytes("nextest/fail/artifacts/junit.xml"),
                "exit_code": 100,
            },
            "loc_tokens": ["src/lib.rs:23"],
            "exp_tokens": ["left: 4", "99"],
        },
        {
            "name": "go_fail",
            "runner": "go",
            "cmd_args": ["go", "test", "-json", "./..."],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("go/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("go/fail/raw.stderr"),
                "exit_code": 1,
            },
            "loc_tokens": ["a_test.go:6"],
            "exp_tokens": ["expected 2", "got 3"],
        },
        {
            "name": "generic_fail",
            "runner": "generic",
            "cmd_args": [],
            "kwargs": {
                "subcmd": "wrap",
                "stdout_bytes": _fixture_bytes("generic/fail/raw.stdout"),
                "stderr_bytes": _fixture_bytes("generic/fail/raw.stderr"),
                "exit_code": 1,
            },
            "loc_tokens": ["src/main.py:12"],
            "exp_tokens": ["boom happens"],
        },
    ]

    rows: list[dict[str, Any]] = []
    all_ok = True
    for c in cases:
        rj = sb.run_fasttest(binary, c["runner"], c["cmd_args"], as_json=True, **c["kwargs"])
        rt = sb.run_fasttest(binary, c["runner"], c["cmd_args"], as_json=False, **c["kwargs"])
        loc_j = check_tokens(rj["stdout"], c["loc_tokens"])
        loc_t = check_tokens(rt["stdout"], c["loc_tokens"])
        exp_j = check_tokens(rj["stdout"], c["exp_tokens"])
        exp_t = check_tokens(rt["stdout"], c["exp_tokens"])
        meta = _extract_first_group_meta(rj["json"])
        ok = loc_j and loc_t and exp_j and exp_t
        if not ok:
            all_ok = False
        rows.append({
            "case": c["name"],
            "json_bytes": len(rj["stdout"]),
            "text_bytes": len(rt["stdout"]),
            "loc_json": loc_j,
            "loc_text": loc_t,
            "exp_json": exp_j,
            "exp_text": exp_t,
            "site_format": _site_format(meta["site"]),
            "evidence": meta["evidence"],
            "needs_raw": meta["needs_raw"],
            "ok": ok,
        })

    return {
        "total": len(rows),
        "loc_json_hits": sum(1 for r in rows if r["loc_json"]),
        "loc_text_hits": sum(1 for r in rows if r["loc_text"]),
        "exp_json_hits": sum(1 for r in rows if r["exp_json"]),
        "exp_text_hits": sum(1 for r in rows if r["exp_text"]),
        "gate_ok": all_ok,
        "cases": rows,
    }


def _cascade_purity_from_json(doc: Optional[dict[str, Any]], has_root: bool) -> Optional[float]:
    if not has_root or not isinstance(doc, dict):
        return 0.0 if not has_root else None
    data = doc.get("data") or {}
    distill = data.get("distill") or {}
    groups = data.get("groups") or (data.get("summary") or {}).get("groups") or []
    clusters = distill.get("root_cause_clusters")
    # Verify actual separation: cascade (src/cascade.py) and unique root (src/db_pool.py:9999)
    # must land in distinct causal_ids rather than collapsing into 1 merged cluster.
    cascade_cids = {g.get("causal_id") for g in groups if isinstance(g, dict) and "cascade.py" in str(g.get("site") or "")}
    root_cids = {g.get("causal_id") for g in groups if isinstance(g, dict) and "db_pool.py:9999" in str(g.get("site") or "")}
    separated = bool(cascade_cids) and bool(root_cids) and cascade_cids.isdisjoint(root_cids)
    if isinstance(clusters, int) and clusters >= 2 and separated:
        return round(min(1.0, 2.0 / float(clusters)), 4)
    if isinstance(clusters, int) and clusters > 0:
        return 0.0 if not separated else round(min(1.0, 2.0 / float(clusters)), 4)
    summary = data.get("summary") or {}
    gt = summary.get("groups_total")
    if isinstance(gt, int) and gt > 0:
        return round(min(1.0, 2.0 / float(gt)), 4)
    if groups:
        return round(min(1.0, 2.0 / float(len(groups))), 4)
    return None


def _cascade_purity_from_text(out: bytes, has_root: bool) -> float:
    if not has_root:
        return 0.0
    txt = out.decode("utf-8", "replace")
    cascade_sites = set(re.findall(r"cascade\.py:(\d+)", txt))
    if len(cascade_sites) <= 1:
        return 1.0
    return round(min(1.0, 2.0 / float(len(cascade_sites) + 1)), 4)


def run_b1b5_suite(
    sb: Sandbox,
    binary: str,
    baseline_bin: Optional[str],
    fp_vnext: Optional[float] = None,
    fp_base: Optional[float] = None,
) -> dict[str, Any]:
    cascade_xml = make_500_cascade_xml()
    big_xml = make_100kb_msg_xml()
    mvn_xml = _fixture_bytes("maven/fail/artifacts/TEST-com.example.CalcTest.xml")
    pos_json = make_vitest_pos_nested_json(sb.repos["vitest"])

    cases = [
        {
            "name": "500cascade_root9999",
            "raw": cascade_xml,
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "kwargs": {"stdout_bytes": b"501 failed in 0.5s\n", "junit_bytes": cascade_xml, "exit_code": 1},
            "loc_tokens": ["db_pool.py:9999"],
            "exp_tokens": ["UNIQUE_ROOT_CAUSE_TOKEN"],
            "is_cascade": True,
        },
        {
            "name": "100kb_filler_tail",
            "raw": big_xml,
            "runner": "pytest",
            "cmd_args": ["pytest"],
            "kwargs": {"stdout_bytes": b"1 failed in 0.1s\n", "junit_bytes": big_xml, "exit_code": 1},
            "loc_tokens": ["big.py:77"],
            "exp_tokens": ["expected: 424242"],
            "is_cascade": False,
        },
        {
            "name": "maven_calc_fail",
            "raw": mvn_xml,
            "runner": "maven",
            "cmd_args": ["mvn", "test"],
            "kwargs": {
                "stdout_bytes": _fixture_bytes("maven/fail/raw.stdout"),
                "fixed_writes": [("target/surefire-reports/TEST-com.example.CalcTest.xml", mvn_xml)],
                "exit_code": 1,
            },
            "loc_tokens": ["CalcTest.java:6"],
            "exp_tokens": ["expected: <200>", "401"],
            "is_cascade": False,
        },
        {
            "name": "vitest_pos_nested",
            "raw": pos_json,
            "runner": "vitest",
            "cmd_args": ["vitest", "run"],
            "kwargs": {"stdout_bytes": b"FAIL POS Checkout\n", "json_output_bytes": pos_json, "exit_code": 1},
            "loc_tokens": ["checkout.test.ts:48"],
            "exp_tokens": ["118.5", "124"],
            "is_cascade": False,
        },
    ]

    rows: list[dict[str, Any]] = []
    for c in cases:
        raw = c["raw"]
        raw_len = max(1, len(raw))
        arms: list[tuple[str, bytes, Optional[dict[str, Any]]]] = [
            ("B1_raw", raw, None),
            ("B2_head_tail_4k", b2_head_tail_4k(raw, 4096), None),
            ("B3_dedup_4k", b3_dedup_4k(raw, 4096), None),
        ]
        if baseline_bin:
            bj = sb.run_fasttest(baseline_bin, c["runner"], c["cmd_args"], as_json=True, **c["kwargs"])
            bt = sb.run_fasttest(baseline_bin, c["runner"], c["cmd_args"], as_json=False, **c["kwargs"])
            arms.append(("B4_baseline_json", bj["stdout"], bj["json"]))
            arms.append(("B4_baseline_text", bt["stdout"], None))
        vj = sb.run_fasttest(binary, c["runner"], c["cmd_args"], as_json=True, **c["kwargs"])
        vt = sb.run_fasttest(binary, c["runner"], c["cmd_args"], as_json=False, **c["kwargs"])
        arms.append(("B5_vnext_json", vj["stdout"], vj["json"]))
        arms.append(("B5_vnext_text", vt["stdout"], None))

        for arm_name, blob, jdoc in arms:
            loc_hit = check_tokens(blob, c["loc_tokens"])
            exp_hit = check_tokens(blob, c["exp_tokens"])
            purity: Optional[float] = None
            if c["is_cascade"]:
                if jdoc is not None:
                    purity = _cascade_purity_from_json(jdoc, loc_hit and exp_hit)
                else:
                    purity = _cascade_purity_from_text(blob, loc_hit and exp_hit)
            fp_rate: Optional[float] = None
            if arm_name.startswith("B5_"):
                fp_rate = fp_vnext
            elif arm_name.startswith("B4_"):
                fp_rate = fp_base
            rows.append({
                "case": c["name"],
                "arm": arm_name,
                "raw_bytes": len(raw),
                "output_bytes": len(blob),
                "compression_ratio": round(raw_len / max(1, len(blob)), 2),
                "loc_hit": loc_hit,
                "exp_hit": exp_hit,
                "cluster_purity": purity,
                "false_pass_rate": fp_rate,
            })

    return {"rows": rows}


def _gen_scale_log(runner: str, target_bytes: int, dst: Path) -> int:
    written = 0
    with open(dst, "wb") as fh:
        if runner == "go":
            fh.write(b'{"Action":"start","Package":"example.com/big"}\n')
            written = len(b'{"Action":"start","Package":"example.com/big"}\n')
            i = 0
            while written < target_bytes - 1024:
                line = f'{{"Action":"output","Package":"example.com/big","Test":"TestP{i}","Output":"log filler line {i:07d} abcdefghijklmnopqrstuvwxyz0123456789\\n"}}\n'.encode("utf-8")
                fh.write(line)
                written += len(line)
                i += 1
            tail = (
                b'{"Action":"run","Package":"example.com/big","Test":"TestTailFail"}\n'
                b'{"Action":"output","Package":"example.com/big","Test":"TestTailFail","Output":"    tail_test.go:9999: expected 200 got 500\\n"}\n'
                b'{"Action":"fail","Package":"example.com/big","Test":"TestTailFail","Elapsed":0.01}\n'
                b'{"Action":"fail","Package":"example.com/big","Elapsed":1.0}\n'
            )
            fh.write(tail)
            written += len(tail)
        elif runner == "cargo":
            header = (
                b"    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.1s\n"
                b"     Running unittests src/lib.rs (target/debug/deps/big-1234)\n\n"
                b"running 10000 tests\n"
            )
            fh.write(header)
            written = len(header)
            i = 0
            while written < target_bytes - 1024:
                line = f"test tests::pass_case_{i:07d}_abcdefghijklmnopqrstuvwxyz0123456789 ... ok\n".encode("utf-8")
                fh.write(line)
                written += len(line)
                i += 1
            tail = (
                b"test tests::tail_fail ... FAILED\n\n"
                b"failures:\n\n"
                b"---- tests::tail_fail stdout ----\n"
                b"thread 'tests::tail_fail' panicked at src/tail.rs:9999:1:\n"
                b"expected 200 got 500\n\n"
                b"failures:\n    tests::tail_fail\n\n"
                b"test result: FAILED. 10000 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"
            )
            fh.write(tail)
            written += len(tail)
        else:
            line_tpl = b"INFO ci-step filler line abcdefghijklmnopqrstuvwxyz01234567890123456789\n"
            while written < target_bytes - 256:
                fh.write(line_tpl)
                written += len(line_tpl)
            tail = b"ERROR src/tail.py:9999: expected 200 got 500\n"
            fh.write(tail)
            written += len(tail)
    return written


def run_scale_suite(sb: Sandbox, binary: str) -> dict[str, Any]:
    rows: list[dict[str, Any]] = []
    all_ok = True
    specs = [
        ("go", ["go", "test", "-json", "./..."], "run", 1, ["tail_test.go:9999"], ["expected 200 got 500"]),
        ("generic", [], "wrap", 1, ["src/tail.py:9999"], ["expected 200 got 500"]),
        ("cargo", ["cargo", "test"], "run", 101, ["src/tail.rs:9999"], ["expected 200 got 500"]),
    ]
    for size_mb in (10, 50):
        target = size_mb * 1024 * 1024
        for runner, cmd_args, subcmd, exit_code, loc_toks, exp_toks in specs:
            log_path = sb.payload_dir / f"scale_{runner}_{size_mb}mb.log"
            actual_bytes = _gen_scale_log(runner, target, log_path)
            res = sb.run_fasttest(
                binary,
                runner,
                cmd_args,
                subcmd=subcmd,
                as_json=True,
                stdout_path=log_path,
                exit_code=exit_code,
                measure_rss=True,
                timeout_wall=120.0,
            )
            log_path.unlink(missing_ok=True)
            loc_hit = check_tokens(res["stdout"], loc_toks)
            exp_hit = check_tokens(res["stdout"], exp_toks)
            json_bytes = len(res["stdout"])
            within_4k = json_bytes <= 4096
            rss_kib = res["peak_rss_kib"]
            rss_ratio = round((rss_kib * 1024) / max(1, actual_bytes), 2) if rss_kib else None
            ok = loc_hit and exp_hit and within_4k and res["valid_json"]
            if not ok:
                all_ok = False
            rows.append({
                "runner": runner,
                "target_mb": size_mb,
                "actual_bytes": actual_bytes,
                "wall_ms": res["wall_ms"],
                "peak_rss_kib": rss_kib,
                "rss_over_raw": rss_ratio,
                "json_bytes": json_bytes,
                "within_4k": within_4k,
                "loc_hit": loc_hit,
                "exp_hit": exp_hit,
                "ok": ok,
            })
    return {"gate_ok": all_ok, "rows": rows}


def _find_on_disk_stdout(state_dir: Path, run_id: str) -> Optional[Path]:
    for root, _dirs, files in os.walk(state_dir):
        if os.path.basename(root) == run_id and "stdout" in files:
            return Path(root) / "stdout"
    return None


def _run_raw_cli(
    binary: str,
    repo: Path,
    state_dir: Path,
    run_id: str,
    offset: int,
    length: int,
) -> bytes:
    env = os.environ.copy()
    env["FASTTEST_CACHE"] = "0"
    env["NO_COLOR"] = "1"
    env["FASTTEST_STATE_DIR"] = str(state_dir)
    cmd = [
        binary,
        "raw",
        run_id,
        "--root",
        str(repo),
        "--state-dir",
        str(state_dir),
        "--stream",
        "stdout",
        "--offset",
        str(offset),
        "--len",
        str(length),
        "--unredacted",
    ]
    proc = subprocess.run(cmd, cwd=str(repo), env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=60, check=False)
    return proc.stdout if proc.returncode == 0 else b""


def run_sha_suite(sb: Sandbox, binary: str) -> dict[str, Any]:
    mixed = ("🔥日本語\r\n\x1b[31mred\x1b[0m line\rline\n".encode("utf-8")) * 500
    binary_blob = bytes(range(256)) * 200
    large_chunk = b"0123456789abcdef" * 64 + b"\n"  # 1025 B
    large_blob = large_chunk * 10240 + b"TAIL_MARKER_END\n"  # ~10.5 MB

    cases = [
        ("mixed_utf8_crlf_ansi", mixed, True),
        ("binary_00_ff", binary_blob, True),
        ("large_10mb", large_blob, False),
    ]
    rows: list[dict[str, Any]] = []
    all_ok = True
    for name, payload, full_cli_check in cases:
        orig_sha = sha256_hex(payload)
        res = sb.run_fasttest(
            binary,
            "generic",
            [],
            subcmd="wrap",
            as_json=True,
            stdout_bytes=payload,
            exit_code=1,
        )
        doc = res["json"] or {}
        run_id = doc.get("run_id") or ""
        data = doc.get("data") or {}
        raw_obj = data.get("raw") or {}
        json_sha = raw_obj.get("stdout_sha256")
        json_sha_match = (json_sha == orig_sha) if isinstance(json_sha, str) else False

        disk_path = _find_on_disk_stdout(res["state_dir"], run_id) if run_id else None
        disk_sha_match = False
        if disk_path is not None and disk_path.exists():
            disk_sha_match = sha256_file(disk_path) == orig_sha

        cli_raw_match = False
        if run_id:
            if full_cli_check:
                got = _run_raw_cli(binary, res["repo"], res["state_dir"], run_id, 0, len(payload))
                cli_raw_match = got == payload
            else:
                head_got = _run_raw_cli(binary, res["repo"], res["state_dir"], run_id, 0, 4096)
                tail_off = len(payload) - 4096
                tail_got = _run_raw_cli(binary, res["repo"], res["state_dir"], run_id, tail_off, 4096)
                cli_raw_match = (head_got == payload[:4096]) and (tail_got == payload[tail_off:])

        ok = disk_sha_match and cli_raw_match and json_sha_match
        if not ok:
            all_ok = False
        rows.append({
            "case": name,
            "bytes": len(payload),
            "orig_sha256": orig_sha[:16],
            "run_id": run_id,
            "disk_sha_match": disk_sha_match,
            "cli_raw_match": cli_raw_match,
            "json_raw_sha_present": isinstance(json_sha, str),
            "json_raw_sha_match": json_sha_match,
            "ok": ok,
        })
    return {"gate_ok": all_ok, "cases": rows}


def print_summary(report: dict[str, Any]) -> None:
    if "fp" in report:
        fp = report["fp"]
        print(f"[fp] {fp['false_passes']}/{fp['total']} false passes ({fp['false_pass_rate'] * 100:.2f}%) gate={fp['gate_ok']}")
        for c in fp["cases"]:
            if c["false_pass"]:
                print(f"  FALSE_PASS: {c['case']} rc={c['rc']} verdict={c['verdict']} verified={c['verified']}")
    if "budget" in report:
        b = report["budget"]
        print(
            f"[budget] cap={b['cap_compliant']}/{b['total']} utf8={b['utf8_valid']}/{b['total']} "
            f"exp={b['exp_hits']}/{b['total']} loc={b['loc_hits']}/{b['total']} "
            f"secret_leaks={b['secret_leaks']} distill_ok={b['distill_audit_ok']}/{b['total'] // 2} gate={b['gate_ok']}"
        )
        for c in b["cases"]:
            if not c["ok"]:
                da = c["distill_audit"]
                reason = []
                if not c["within_cap"]: reason.append(f"bytes={c['output_bytes']}>{c['cap']}")
                if not c["valid_utf8"]: reason.append("bad_utf8")
                if not c["valid_json"]: reason.append("bad_json")
                if not c["exp_hit"]: reason.append("miss_exp")
                if not c["loc_hit"]: reason.append("miss_loc")
                if c["secret_leaked"]: reason.append("SECRET_LEAK")
                if da and not da["ok"]: reason.append("distill:" + ",".join(da["errors"][:3]))
                print(f"  FAIL: {c['case']} ({c['format']}): {' '.join(reason)}")
    if "recall" in report:
        r = report["recall"]
        print(
            f"[recall] loc_json={r['loc_json_hits']}/{r['total']} loc_text={r['loc_text_hits']}/{r['total']} "
            f"exp_json={r['exp_json_hits']}/{r['total']} exp_text={r['exp_text_hits']}/{r['total']} gate={r['gate_ok']}"
        )
    if "b1b5" in report:
        print("[b1b5] case | arm | out_B | cr | loc | exp | purity")
        for row in report["b1b5"]["rows"]:
            pur = "-" if row["cluster_purity"] is None else f"{row['cluster_purity']:.2f}"
            print(
                f"  {row['case']:20s} | {row['arm']:17s} | {row['output_bytes']:7d} | "
                f"{row['compression_ratio']:6.2f}x | {'Y' if row['loc_hit'] else 'N'} | "
                f"{'Y' if row['exp_hit'] else 'N'} | {pur}"
            )
    if "scale" in report:
        print(f"[scale] gate={report['scale']['gate_ok']}")
        for row in report["scale"]["rows"]:
            print(
                f"  {row['runner']:7s} {row['target_mb']:2d}MB: {row['wall_ms']:8.1f}ms "
                f"rss={row['peak_rss_kib']}KiB ({row['rss_over_raw']}x) json={row['json_bytes']}B "
                f"loc={'Y' if row['loc_hit'] else 'N'} exp={'Y' if row['exp_hit'] else 'N'}"
            )
    if "sha" in report:
        s = report["sha"]
        print(f"[sha] gate={s['gate_ok']}")
        for c in s["cases"]:
            print(
                f"  {c['case']:22s}: disk={'Y' if c['disk_sha_match'] else 'N'} "
                f"cli_raw={'Y' if c['cli_raw_match'] else 'N'} "
                f"json_sha={'Y' if c['json_raw_sha_match'] else ('ABSENT' if not c['json_raw_sha_present'] else 'MISMATCH')}"
            )


def main() -> int:
    ap = argparse.ArgumentParser(description="FastTest vNext adversarial & B1-B5 eval harness")
    ap.add_argument("--bin", required=True, help="Path to vNext fasttest binary")
    ap.add_argument("--baseline", default=None, help="Optional baseline fasttest binary for B4")
    ap.add_argument(
        "--suite",
        default="all",
        choices=("all", "fp", "budget", "recall", "b1b5", "scale", "sha"),
        help="Suite to run",
    )
    ap.add_argument("--out", default=None, help="Optional JSON report output path")
    ap.add_argument("--fail-on-gate", action="store_true", help="Exit non-zero if any gate fails")
    args = ap.parse_args()

    binary = str(Path(args.bin).resolve())
    baseline = str(Path(args.baseline).resolve()) if args.baseline else None
    if not os.path.isfile(binary):
        print(f"error: binary not found: {binary}", file=sys.stderr)
        return 2
    if baseline and not os.path.isfile(baseline):
        print(f"error: baseline binary not found: {baseline}", file=sys.stderr)
        return 2

    tmp_dir = Path(tempfile.mkdtemp(prefix="fasttest-vnext-eval-"))
    report: dict[str, Any] = {
        "binary": binary,
        "baseline": baseline,
        "suite": args.suite,
    }
    try:
        sb = Sandbox(tmp_dir)
        suite = args.suite
        if suite in ("all", "fp"):
            report["fp"] = run_fp_suite(sb, binary)
        if suite in ("all", "budget"):
            report["budget"] = run_budget_suite(sb, binary)
        if suite in ("all", "recall"):
            report["recall"] = run_recall_suite(sb, binary)
        if suite in ("all", "b1b5"):
            fp_vnext = report["fp"]["false_pass_rate"] if "fp" in report else None
            fp_base = run_fp_suite(sb, baseline)["false_pass_rate"] if (baseline and "fp" in report) else None
            report["b1b5"] = run_b1b5_suite(sb, binary, baseline, fp_vnext=fp_vnext, fp_base=fp_base)
        if suite in ("all", "scale"):
            report["scale"] = run_scale_suite(sb, binary)
        if suite in ("all", "sha"):
            report["sha"] = run_sha_suite(sb, binary)
    finally:
        safe_rmtree(tmp_dir)

    print_summary(report)

    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    if args.fail_on_gate:
        for key in ("fp", "budget", "recall", "scale", "sha"):
            if key in report and not report[key].get("gate_ok", True):
                return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
